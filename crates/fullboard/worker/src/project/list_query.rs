use serde::Deserialize;
use serde_json::Value;
use worker::{Request, d1::D1Type};

#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub name: &'static str,
    pub sql: &'static str,
    #[allow(dead_code)]
    pub integer: bool,
}

pub(crate) const fn field(name: &'static str, sql: &'static str, integer: bool) -> Field {
    Field { name, sql, integer }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: Option<String>,
    #[serde(default)]
    values: Vec<Value>,
}

pub(crate) struct Plan {
    pub limit: usize,
    pub offset: usize,
    pub include_total: bool,
    conditions: Vec<(String, Vec<Value>)>,
    pub(crate) order: Vec<(&'static str, bool)>,
    cursor: Option<(String, bool)>,
    search: Option<(&'static str, String)>,
}

impl Plan {
    pub(crate) fn parse(request: &Request, fields: &[Field], default_limit: usize) -> std::result::Result<Self, ()> {
        let url = request.url().map_err(|_| ())?;
        let mut plan = Self {
            limit: default_limit,
            offset: 0,
            include_total: true,
            conditions: Vec::new(),
            order: Vec::new(),
            cursor: None,
            search: None,
        };
        let mut queries = 0;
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
                    match fields.iter().find(|field| field.name == "search") {
                        Some(field) => plan.search = Some((field.sql, value.into_owned())),
                        None => return Err(()),
                    }
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > 100 || value.len() > 4096 {
                        return Err(());
                    }
                    let query: Wire = serde_json::from_str(&value).map_err(|_| ())?;
                    match query.method.as_str() {
                        "limit" => plan.limit = integer(&query, 1)?,
                        "offset" => plan.offset = integer(&query, 0)?,
                        "orderAsc" | "orderDesc" => {
                            let Some(field) = query
                                .attribute
                                .as_deref()
                                .and_then(|name| fields.iter().find(|field| field.name == name))
                            else {
                                return Err(());
                            };
                            plan.order.push((field.sql, query.method == "orderAsc"));
                        }
                        "cursorAfter" | "cursorBefore" => {
                            let Some(id) = query.values.first().and_then(Value::as_str) else {
                                return Err(());
                            };
                            plan.cursor = Some((id.to_owned(), query.method == "cursorAfter"));
                        }
                        "select" => return Err(()),
                        "isNull" | "isNotNull" => {
                            let Some(field) = find(&query, fields) else { return Err(()) };
                            let sql = if query.method == "isNull" {
                                format!("{} IS NULL", field.sql)
                            } else {
                                format!("{} IS NOT NULL", field.sql)
                            };
                            plan.conditions.push((sql, Vec::new()));
                        }
                        "between" => {
                            let Some(field) = find(&query, fields) else { return Err(()) };
                            if query.values.len() != 2 {
                                return Err(());
                            }
                            plan.conditions.push((format!("{} BETWEEN ? AND ?", field.sql), query.values.clone()));
                        }
                        "search" => {
                            let Some(field) = find(&query, fields) else { return Err(()) };
                            let Some(term) = query.values.first().and_then(Value::as_str) else {
                                return Err(());
                            };
                            plan.search = Some((field.sql, term.to_owned()));
                        }
                        "equal" | "notEqual" | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual"
                        | "contains" | "startsWith" | "endsWith" => {
                            let Some(field) = find(&query, fields) else { return Err(()) };
                            let (sql, values) = comparison(&query, field)?;
                            plan.conditions.push((sql, values));
                        }
                        _ => return Err(()),
                    }
                }
                _ => (),
            }
        }
        Ok(plan)
    }

    pub(crate) fn filter_sql(&self) -> (String, Vec<Value>) {
        let mut sql = String::new();
        let mut values = Vec::new();
        for (condition, condition_values) in &self.conditions {
            sql.push_str(" AND (");
            sql.push_str(condition);
            sql.push(')');
            values.extend(condition_values.iter().cloned());
        }
        if let Some((field, term)) = &self.search {
            sql.push_str(&format!(" AND instr(lower({field}),lower(?))>0"));
            values.push(Value::String(term.clone()));
        }
        (sql, values)
    }

    pub(crate) fn order_sql(&self, default: &[(&'static str, bool)], tie: &str) -> String {
        let order = if self.order.is_empty() { default } else { &self.order };
        let mut clauses = order
            .iter()
            .map(|(field, ascending)| format!("{field} {}", if *ascending { "ASC" } else { "DESC" }))
            .collect::<Vec<_>>();
        if order.first().map_or(true, |(field, _)| *field != "rowid") {
            let ascending = order.first().map_or(true, |(_, ascending)| *ascending);
            clauses.push(format!("{tie} {}", if ascending { "ASC" } else { "DESC" }));
        }
        clauses.join(",")
    }

    pub(crate) fn cursor(&self) -> Option<(&str, bool)> {
        self.cursor.as_ref().map(|(id, after)| (id.as_str(), *after))
    }

    pub(crate) fn cursor_condition(
        &self,
        field: &str,
        integer: bool,
        sequence: i64,
        value: &Value,
        after: bool,
        tie: &str,
    ) -> Option<(String, Vec<Value>)> {
        let ascending = self.order.first().map_or(true, |(_, ascending)| *ascending);
        let forward = ascending == after;
        let operator = if forward { ">" } else { "<" };
        let field_sql = format!("({field})");
        let sql = format!("({field_sql} {operator} ? OR ({field_sql} = ? AND {tie} {operator} ?))");
        let mut values = vec![value.clone(), value.clone(), Value::Number(sequence.into())];
        if integer {
            for value in &mut values {
                if let Some(text) = value.as_str().and_then(|text| text.parse::<i64>().ok()) {
                    *value = Value::Number(text.into());
                }
            }
        }
        Some((sql, values))
    }
}

fn find<'a>(query: &Wire, fields: &'a [Field]) -> Option<&'a Field> {
    query.attribute.as_deref().and_then(|name| fields.iter().find(|field| field.name == name))
}

fn comparison(query: &Wire, field: &Field) -> std::result::Result<(String, Vec<Value>), ()> {
    let values = query.values.clone();
    match query.method.as_str() {
        "equal" | "notEqual" => {
            if values.is_empty() {
                return Err(());
            }
            let negate = query.method == "notEqual";
            if values.len() == 1 {
                Ok((format!("{} {} ?", field.sql, if negate { "!=" } else { "=" }), values))
            } else {
                let marks = vec!["?"; values.len()].join(",");
                Ok((format!("{} {}IN ({marks})", field.sql, if negate { "NOT " } else { "" }), values))
            }
        }
        "contains" | "startsWith" | "endsWith" => {
            let Some(term) = values.first().and_then(Value::as_str) else { return Err(()) };
            let pattern = match query.method.as_str() {
                "startsWith" => format!("{}%", escape_like(term)),
                "endsWith" => format!("%{}", escape_like(term)),
                _ => format!("%{}%", escape_like(term)),
            };
            Ok((format!("{} LIKE ? ESCAPE '\\'", field.sql), vec![Value::String(pattern)]))
        }
        _ => {
            let Some(value) = values.first() else { return Err(()) };
            let operator = match query.method.as_str() {
                "lessThan" => "<",
                "lessThanEqual" => "<=",
                "greaterThan" => ">",
                _ => ">=",
            };
            Ok((format!("{} {operator} ?", field.sql), vec![value.clone()]))
        }
    }
}

fn escape_like(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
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
