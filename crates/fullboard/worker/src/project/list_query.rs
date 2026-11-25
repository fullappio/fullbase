use serde::Deserialize;
use serde_json::Value;
use worker::{Request, d1::D1Type};

/// The reference caps every reported list total at `APP_LIMIT_COUNT` (5000).
pub(crate) const TOTAL_LIMIT: u32 = 5000;

/// A list may not ask for more rows than the reference count cap; a larger
/// page cannot be observed through `total` anyway and a bounded page keeps the
/// expensive orders on the project catalogs from scanning the whole table.
const LIMIT_MAX: usize = 5000;
const QUERIES_MAX: usize = 100;
const QUERY_BYTES_MAX: usize = 4096;
const VALUES_MAX: usize = 100;
const ORDER_MAX: usize = 16;
const SEARCH_MAX: usize = 256;
const ID_MAX: usize = 64;

/// One validated attribute a list can filter, order or select by.
///
/// `sql` must be a constant column expression written in this crate; a caller
/// never supplies it, so no user input reaches the generated SQL as an
/// identifier. User-supplied values are always bound as parameters.
#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub name: &'static str,
    pub sql: &'static str,
    pub integer: bool,
    /// A JSON array column: `contains`/`containsAny`/`containsAll` read its
    /// members instead of matching a substring.
    pub array: bool,
    /// Whether `select` may name the attribute. The reference enables this per
    /// collection (`Queries\Base::isSelectQueryAllowed()`), not globally.
    pub selectable: bool,
}

pub(crate) const fn field(name: &'static str, sql: &'static str, integer: bool) -> Field {
    Field { name, sql, integer, array: false, selectable: false }
}

/// A JSON array attribute. The reference only allows the containment filters
/// (`contains`, `containsAny`, `containsAll`, `notContains`) and null checks on
/// an array attribute.
#[allow(dead_code)]
pub(crate) const fn array_field(name: &'static str, sql: &'static str) -> Field {
    Field { name, sql, integer: false, array: true, selectable: false }
}

/// An attribute the collection's reference validator exposes to `select`.
#[allow(dead_code)]
pub(crate) const fn selectable_field(name: &'static str, sql: &'static str, integer: bool) -> Field {
    Field { name, sql, integer, array: false, selectable: true }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: Option<String>,
    #[serde(default)]
    values: Vec<Value>,
}

/// A parsed `cursorAfter`/`cursorBefore` query.
#[derive(Clone)]
struct Cursor {
    id: String,
    after: bool,
}

/// A text predicate: `search` (or `notSearch`) over one attribute.
struct Search {
    sql: &'static str,
    term: String,
    negate: bool,
}

/// A compiled filter predicate and the values it binds, in placeholder order.
struct Condition {
    sql: String,
    values: Vec<Value>,
}

pub(crate) struct Plan {
    pub limit: usize,
    pub offset: usize,
    pub include_total: bool,
    /// The compiled order, as `(column expression, ascending)`. Call sites read
    /// the first entry to resolve a cursor; `order_sql` renders all of them.
    pub(crate) order: Vec<(&'static str, bool)>,
    order_integer: Vec<bool>,
    conditions: Vec<Condition>,
    searches: Vec<Search>,
    cursor: Option<Cursor>,
    random: bool,
    selections: Vec<&'static str>,
    select_all: bool,
}

impl Plan {
    pub(crate) fn parse(request: &Request, fields: &[Field], default_limit: usize) -> std::result::Result<Self, ()> {
        let url = request.url().map_err(|_| ())?;
        let mut plan = Self {
            limit: default_limit.min(LIMIT_MAX),
            offset: 0,
            include_total: true,
            conditions: Vec::new(),
            order: Vec::new(),
            order_integer: Vec::new(),
            searches: Vec::new(),
            cursor: None,
            random: false,
            selections: Vec::new(),
            select_all: false,
        };
        let mut queries = 0;
        let mut limit_set = false;
        let mut offset_set = false;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "total" => {
                    plan.include_total = match value.as_ref() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(()),
                    };
                }
                "search" => {
                    if value.is_empty() {
                        continue;
                    }
                    let Some(field) = fields.iter().find(|field| field.name == "search") else {
                        return Err(());
                    };
                    plan.push_search(field, &value, false)?;
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > QUERIES_MAX || value.len() > QUERY_BYTES_MAX {
                        return Err(());
                    }
                    let query: Wire = serde_json::from_str(&value).map_err(|_| ())?;
                    plan.apply(&query, fields, &mut limit_set, &mut offset_set)?;
                }
                _ => (),
            }
        }
        if plan.order.len() > ORDER_MAX {
            return Err(());
        }
        Ok(plan)
    }

    fn apply(
        &mut self,
        query: &Wire,
        fields: &[Field],
        limit_set: &mut bool,
        offset_set: &mut bool,
    ) -> std::result::Result<(), ()> {
        match query.method.as_str() {
            "limit" => {
                let limit = integer(query, 1)?;
                if limit == 0 {
                    return Err(());
                }
                if !*limit_set {
                    self.limit = limit.min(LIMIT_MAX);
                    *limit_set = true;
                }
            }
            "offset" => {
                let offset = integer(query, 0)?;
                if !*offset_set {
                    self.offset = offset;
                    *offset_set = true;
                }
            }
            "orderAsc" | "orderDesc" => {
                let attribute = query.attribute.as_deref().unwrap_or_default();
                let field = if attribute.is_empty() {
                    // `Query::orderAsc()`/`orderDesc()` without an attribute order
                    // by the collection sequence.
                    fields.iter().find(|field| field.name == "$sequence").ok_or(())?
                } else {
                    find(query, fields).ok_or(())?
                };
                if field.array {
                    return Err(());
                }
                self.order.push((field.sql, query.method == "orderAsc"));
                self.order_integer.push(field.integer);
            }
            "orderRandom" => self.random = true,
            "cursorAfter" | "cursorBefore" => {
                let Some(id) = cursor_id(&query.values) else { return Err(()) };
                if id.is_empty() || id.len() > ID_MAX {
                    return Err(());
                }
                if self.cursor.is_none() {
                    self.cursor = Some(Cursor { id: id.to_owned(), after: query.method == "cursorAfter" });
                }
            }
            "select" => {
                // Only a collection whose reference validator allows `select`
                // exposes a selectable field; schedules, transfers and video
                // profiles reject it with the reference `general_query_invalid`.
                if !fields.iter().any(|field| field.selectable) {
                    return Err(());
                }
                if query.values.is_empty() {
                    return Err(());
                }
                for value in &query.values {
                    let name = value.as_str().ok_or(())?;
                    if name == "*" {
                        self.select_all = true;
                        continue;
                    }
                    if name.is_empty() || name.len() > 128 || name.contains('.') {
                        return Err(());
                    }
                    let Some(field) = fields.iter().find(|field| field.name == name && field.selectable) else {
                        return Err(());
                    };
                    if !self.selections.iter().any(|selected| *selected == field.name) {
                        self.selections.push(field.name);
                    }
                }
            }
            "isNull" | "isNotNull" => {
                let Some(field) = find(query, fields) else { return Err(()) };
                if !query.values.is_empty() {
                    return Err(());
                }
                let sql = if query.method == "isNull" {
                    format!("{} IS NULL", field.sql)
                } else {
                    format!("{} IS NOT NULL", field.sql)
                };
                self.conditions.push(Condition { sql, values: Vec::new() });
            }
            "between" | "notBetween" => {
                let Some(field) = find(query, fields) else { return Err(()) };
                if field.array || query.values.len() != 2 {
                    return Err(());
                }
                let values = query.values.iter().map(|value| coerce(field, value)).collect::<Vec<_>>();
                let operator = if query.method == "notBetween" { "NOT BETWEEN" } else { "BETWEEN" };
                self.conditions.push(Condition { sql: format!("{} {operator} ? AND ?", field.sql), values });
            }
            "search" | "notSearch" => {
                let Some(field) = find(query, fields) else { return Err(()) };
                if field.integer || field.array {
                    return Err(());
                }
                let Some(term) = query.values.first().and_then(Value::as_str) else { return Err(()) };
                if query.values.len() != 1 {
                    return Err(());
                }
                self.push_search(field, term, query.method == "notSearch")?;
            }
            "equal" | "notEqual" | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "contains"
            | "containsAny" | "containsAll" | "notContains" | "startsWith" | "notStartsWith" | "endsWith"
            | "notEndsWith" => {
                let Some(field) = find(query, fields) else { return Err(()) };
                self.conditions.push(comparison(query, field)?);
            }
            _ => return Err(()),
        }
        Ok(())
    }

    fn push_search(&mut self, field: &Field, term: &str, negate: bool) -> std::result::Result<(), ()> {
        let term = term.trim();
        if term.is_empty() || term.chars().count() > SEARCH_MAX {
            return Err(());
        }
        self.searches.push(Search { sql: field.sql, term: term.to_owned(), negate });
        Ok(())
    }

    /// The filter fragment appended after the fixed tenant predicate. Every
    /// placeholder is positional (`?`), so call sites bind these values after
    /// their fixed parameters.
    pub(crate) fn filter_sql(&self) -> (String, Vec<Value>) {
        let mut sql = String::new();
        let mut values = Vec::new();
        for condition in &self.conditions {
            sql.push_str(" AND (");
            sql.push_str(&condition.sql);
            sql.push(')');
            values.extend(condition.values.iter().cloned());
        }
        for search in &self.searches {
            sql.push_str(" AND instr(lower(");
            sql.push_str(search.sql);
            sql.push_str("),lower(?))");
            sql.push_str(if search.negate { "=0" } else { ">0" });
            values.push(Value::String(search.term.clone()));
        }
        (sql, values)
    }

    /// The `ORDER BY` body. The tie-break is appended unless the caller already
    /// ordered by it, and follows the leading order direction, so the keyset in
    /// `cursor_condition`/`keyset_sql` matches the page order exactly.
    pub(crate) fn order_sql(&self, default: &[(&'static str, bool)], tie: &str) -> String {
        if self.random {
            return "RANDOM()".to_owned();
        }
        let order: &[(&'static str, bool)] = if self.order.is_empty() { default } else { &self.order };
        let mut clauses = order
            .iter()
            .map(|(field, ascending)| format!("{field} {}", if *ascending { "ASC" } else { "DESC" }))
            .collect::<Vec<_>>();
        if !order.iter().any(|(field, _)| *field == tie) {
            let ascending = order.first().map_or(true, |(_, ascending)| *ascending);
            clauses.push(format!("{tie} {}", if ascending { "ASC" } else { "DESC" }));
        }
        clauses.join(",")
    }

    pub(crate) fn cursor(&self) -> Option<(&str, bool)> {
        self.cursor.as_ref().map(|cursor| (cursor.id.as_str(), cursor.after))
    }

    /// Compatibility keyset for a call site that reads only the leading order
    /// value of the cursor row.
    ///
    /// A caller that can read every order value uses `keyset_sql` instead; this
    /// wrapper is exact when the plan has at most one order column (the common
    /// shape) and keeps the leading-column behaviour for multi-column plans.
    pub(crate) fn cursor_condition(
        &self,
        field: &str,
        integer: bool,
        sequence: i64,
        value: &Value,
        after: bool,
        tie: &str,
    ) -> Option<(String, Vec<Value>)> {
        if self.random {
            // A random order has no stable boundary; the reference resolves the
            // cursor but the adapter adds no condition for it.
            return Some(("1".to_owned(), Vec::new()));
        }
        if self.order.len() == 1 && self.order[0].0 == field {
            return self.keyset_sql(&[value.clone()], &Value::Number(sequence.into()), after, tie);
        }
        let ascending = self.order.first().map_or(true, |(_, ascending)| *ascending);
        let forward = ascending == after;
        let operator = if forward { ">" } else { "<" };
        let field_sql = format!("({field})");
        let mut values = vec![value.clone(), value.clone(), Value::Number(sequence.into())];
        if integer {
            for value in values.iter_mut().take(2) {
                *value = coerce_integer(value);
            }
        }
        let sql = format!("({field_sql} {operator} ? OR ({field_sql} = ? AND {tie} {operator} ?))");
        Some((sql, values))
    }

    /// The full lexicographic keyset over every order column, plus the unique
    /// tie-break (`$sequence`/rowid for the project resources).
    ///
    /// `values` is aligned with `order`; `tie_value` is the cursor row's
    /// tie-break value. Returns `None` when the caller cannot supply a complete
    /// cursor row or one of its order values is null (the reference reports
    /// `database_query_order_null` for that case).
    #[allow(dead_code)]
    pub(crate) fn keyset_sql(
        &self,
        values: &[Value],
        tie_value: &Value,
        after: bool,
        tie: &str,
    ) -> Option<(String, Vec<Value>)> {
        if self.random {
            return Some(("1".to_owned(), Vec::new()));
        }
        if values.len() != self.order.len() || values.iter().any(Value::is_null) {
            return None;
        }
        let values = values
            .iter()
            .enumerate()
            .map(|(index, value)| coerce_integer_if(self.order_integer.get(index).copied().unwrap_or(false), value))
            .collect::<Vec<_>>();
        let tie_ascending = self.order.first().map_or(true, |(_, ascending)| *ascending);
        if self.order.is_empty() {
            let operator = if tie_ascending == after { ">" } else { "<" };
            return Some((format!("({tie} {operator} ?)"), vec![tie_value.clone()]));
        }
        let mut clauses = Vec::with_capacity(self.order.len() + 1);
        let mut condition_values = Vec::with_capacity(values.len() * 2 + 1);
        for (index, (field, ascending)) in self.order.iter().enumerate() {
            let forward = *ascending == after;
            let operator = if forward { ">" } else { "<" };
            let mut parts = Vec::with_capacity(index + 1);
            for previous in 0..index {
                parts.push(format!("{} = ?", self.order[previous].0));
                condition_values.push(values[previous].clone());
            }
            parts.push(format!("{field} {operator} ?"));
            condition_values.push(values[index].clone());
            clauses.push(format!("({})", parts.join(" AND ")));
        }
        let mut parts = self.order.iter().map(|(field, _)| format!("{field} = ?")).collect::<Vec<_>>();
        condition_values.extend(values.iter().take(self.order.len()).cloned());
        let operator = if tie_ascending == after { ">" } else { "<" };
        parts.push(format!("{tie} {operator} ?"));
        condition_values.push(tie_value.clone());
        clauses.push(format!("({})", parts.join(" AND ")));
        Some((format!("({})", clauses.join(" OR ")), condition_values))
    }

    /// The reference count honours filters only; `total=false` returns 0 and a
    /// larger count is capped at `APP_LIMIT_COUNT`.
    #[allow(dead_code)]
    pub(crate) fn total(&self, count: u32) -> u32 {
        if self.include_total { count.min(TOTAL_LIMIT) } else { 0 }
    }

    /// Whether the caller selected a subset of attributes.
    #[allow(dead_code)]
    pub(crate) fn projected(&self) -> bool {
        !self.select_all && !self.selections.is_empty()
    }

    /// Apply a validated `select` projection to a model. Internal `$…`
    /// attributes are always preserved, matching the reference
    /// `applySelectFiltersToDocuments()`.
    #[allow(dead_code)]
    pub(crate) fn project(&self, document: &mut Value) {
        if !self.projected() {
            return;
        }
        if let Some(object) = document.as_object_mut() {
            object.retain(|key, _| key.starts_with('$') || self.selections.iter().any(|name| name == key));
        }
    }
}

fn find<'a>(query: &Wire, fields: &'a [Field]) -> Option<&'a Field> {
    query.attribute.as_deref().and_then(|name| fields.iter().find(|field| field.name == name))
}

fn cursor_id(values: &[Value]) -> Option<&str> {
    match values.first()? {
        Value::String(id) => Some(id),
        // The PHP server SDK serialises a cursor Document as `{"$id": "…"}`.
        Value::Object(object) => object.get("$id")?.as_str(),
        _ => None,
    }
}

fn comparison(query: &Wire, field: &Field) -> std::result::Result<Condition, ()> {
    let values = &query.values;
    if values.is_empty() || values.len() > VALUES_MAX {
        return Err(());
    }
    match query.method.as_str() {
        "equal" | "notEqual" => {
            if field.array {
                return Err(());
            }
            let values = values.iter().map(|value| coerce(field, value)).collect::<Vec<_>>();
            let marks = vec!["?"; values.len()].join(",");
            let operator = if query.method == "notEqual" { "NOT IN" } else { "IN" };
            Ok(Condition { sql: format!("{} {operator} ({marks})", field.sql), values })
        }
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
            if field.array || values.len() != 1 {
                return Err(());
            }
            let operator = match query.method.as_str() {
                "lessThan" => "<",
                "lessThanEqual" => "<=",
                "greaterThan" => ">",
                _ => ">=",
            };
            Ok(Condition { sql: format!("{} {operator} ?", field.sql), values: vec![coerce(field, &values[0])] })
        }
        "contains" | "containsAny" | "containsAll" | "notContains" => containment(query, field),
        "startsWith" | "notStartsWith" | "endsWith" | "notEndsWith" => {
            if field.array || field.integer || values.len() != 1 {
                return Err(());
            }
            let Some(term) = values[0].as_str() else { return Err(()) };
            let pattern = match query.method.as_str() {
                "startsWith" | "notStartsWith" => format!("{}%", escape_like(term)),
                _ => format!("%{}", escape_like(term)),
            };
            let negate = query.method.starts_with("not");
            Ok(Condition {
                sql: format!("{} {}LIKE ? ESCAPE '\\'", field.sql, if negate { "NOT " } else { "" }),
                values: vec![Value::String(pattern)],
            })
        }
        _ => Err(()),
    }
}

fn containment(query: &Wire, field: &Field) -> std::result::Result<Condition, ()> {
    let values = &query.values;
    if field.array {
        let marks = vec!["?"; values.len()].join(",");
        let matched =
            format!("EXISTS (SELECT 1 FROM json_each({}) AS member WHERE member.value IN ({marks}))", field.sql);
        return match query.method.as_str() {
            "contains" | "containsAny" => {
                Ok(Condition { sql: matched, values: values.iter().map(|value| coerce(field, value)).collect() })
            }
            "notContains" => Ok(Condition {
                sql: format!("NOT ({matched})"),
                values: values.iter().map(|value| coerce(field, value)).collect(),
            }),
            "containsAll" => {
                let parts = values
                    .iter()
                    .map(|_| {
                        format!("EXISTS (SELECT 1 FROM json_each({}) AS member WHERE member.value = ?)", field.sql)
                    })
                    .collect::<Vec<_>>();
                Ok(Condition {
                    sql: format!("({})", parts.join(" AND ")),
                    values: values.iter().map(|value| coerce(field, value)).collect(),
                })
            }
            _ => Err(()),
        };
    }
    if field.integer {
        return Err(());
    }
    let patterns = values
        .iter()
        .map(|value| value.as_str().map(|term| format!("%{}%", escape_like(term))).ok_or(()))
        .collect::<std::result::Result<Vec<_>, ()>>()?;
    let parts = patterns.iter().map(|_| format!("{} LIKE ? ESCAPE '\\'", field.sql)).collect::<Vec<_>>();
    Ok(match query.method.as_str() {
        "contains" | "containsAny" => Condition {
            sql: format!("({})", parts.join(" OR ")),
            values: patterns.into_iter().map(Value::String).collect(),
        },
        "containsAll" => Condition {
            sql: format!("({})", parts.join(" AND ")),
            values: patterns.into_iter().map(Value::String).collect(),
        },
        "notContains" => Condition {
            sql: format!("NOT ({})", parts.join(" OR ")),
            values: patterns.into_iter().map(Value::String).collect(),
        },
        _ => return Err(()),
    })
}

fn escape_like(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn coerce(field: &Field, value: &Value) -> Value {
    if field.integer { coerce_integer(value) } else { value.clone() }
}

fn coerce_integer_if(integer: bool, value: &Value) -> Value {
    if integer { coerce_integer(value) } else { value.clone() }
}

fn coerce_integer(value: &Value) -> Value {
    match value {
        Value::String(text) => match text.parse::<i64>() {
            Ok(number) => Value::Number(number.into()),
            Err(_) => value.clone(),
        },
        Value::Bool(boolean) => Value::Number(i64::from(*boolean).into()),
        _ => value.clone(),
    }
}

fn integer(query: &Wire, default: i64) -> std::result::Result<usize, ()> {
    match query.values.first() {
        None => usize::try_from(default).map_err(|_| ()),
        Some(value) => {
            let value = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())).ok_or(())?;
            usize::try_from(value).map_err(|_| ())
        }
    }
}

pub(crate) fn bind_values(values: &[Value]) -> Vec<D1Type<'_>> {
    values
        .iter()
        .map(|value| match value {
            Value::Number(number) if number.as_i64().is_some() => D1Type::Integer(number.as_i64().unwrap_or(0) as i32),
            Value::Number(number) => D1Type::Real(number.as_f64().unwrap_or_default()),
            Value::Bool(boolean) => D1Type::Integer(i32::from(*boolean)),
            Value::Null => D1Type::Null,
            Value::String(text) => D1Type::Text(text),
            _ => D1Type::Text(""),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            limit: 25,
            offset: 0,
            include_total: true,
            order: vec![("active", true), ("schedule", false)],
            order_integer: vec![true, false],
            conditions: Vec::new(),
            searches: Vec::new(),
            cursor: None,
            random: false,
            selections: Vec::new(),
            select_all: false,
        }
    }

    #[test]
    fn keyset_after_walks_every_order_column_and_the_tie() {
        let (sql, values) = plan()
            .keyset_sql(
                &[Value::String("1".to_owned()), Value::String("beta".to_owned())],
                &Value::from(7i64),
                true,
                "rowid",
            )
            .expect("keyset");
        assert_eq!(
            sql,
            "((active > ?) OR (active = ? AND schedule < ?) OR (active = ? AND schedule = ? AND rowid > ?))"
        );
        assert_eq!(
            values,
            vec![
                Value::from(1),
                Value::from(1),
                Value::String("beta".to_owned()),
                Value::from(1),
                Value::String("beta".to_owned()),
                Value::from(7),
            ]
        );
    }

    #[test]
    fn keyset_before_mirrors_every_comparison() {
        let (sql, values) = plan()
            .keyset_sql(&[Value::from(1), Value::String("beta".to_owned())], &Value::from(7i64), false, "rowid")
            .expect("keyset");
        assert_eq!(
            sql,
            "((active < ?) OR (active = ? AND schedule > ?) OR (active = ? AND schedule = ? AND rowid < ?))"
        );
        assert_eq!(values.len(), 6);
    }

    #[test]
    fn keyset_rejects_a_null_or_incomplete_cursor_row() {
        let plan = plan();
        assert!(
            plan.keyset_sql(&[Value::Null, Value::String("beta".to_owned())], &Value::from(1), true, "rowid").is_none()
        );
        assert!(plan.keyset_sql(&[Value::from(1)], &Value::from(1), true, "rowid").is_none());
        assert!(
            plan.keyset_sql(&[Value::from(1), Value::from(2), Value::from(3)], &Value::from(1), true, "rowid")
                .is_none()
        );
    }

    #[test]
    fn random_order_ignores_the_cursor_boundary() {
        let mut plan = plan();
        plan.random = true;
        assert_eq!(plan.order_sql(&[], "rowid"), "RANDOM()");
        assert_eq!(
            plan.cursor_condition("active", true, 7, &Value::from(1), true, "rowid"),
            Some(("1".to_owned(), Vec::new()))
        );
    }

    #[test]
    fn single_order_cursor_is_a_full_keyset() {
        let mut plan = plan();
        plan.order = vec![("active", false)];
        plan.order_integer = vec![true];
        let (sql, values) =
            plan.cursor_condition("active", true, 9, &Value::String("1".to_owned()), true, "rowid").expect("keyset");
        assert_eq!(sql, "((active < ?) OR (active = ? AND rowid < ?))");
        assert_eq!(values, vec![Value::from(1), Value::from(1), Value::from(9)]);
    }

    #[test]
    fn total_is_capped_and_disabled_without_counting() {
        let mut plan = plan();
        assert_eq!(plan.total(9_000), TOTAL_LIMIT);
        assert_eq!(plan.total(12), 12);
        plan.include_total = false;
        assert_eq!(plan.total(12), 0);
    }
}
