use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use worker::{Response, Result};

use crate::{databases::Family, http};

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) enum Direction {
    Increment,
    Decrement,
}

impl Direction {
    pub(super) fn bound_name(self) -> &'static str {
        match self {
            Self::Increment => "max",
            Self::Decrement => "min",
        }
    }

    fn limit_name(self) -> &'static str {
        match self {
            Self::Increment => "maximum",
            Self::Decrement => "minimum",
        }
    }

    fn add<T>(self, current: T, delta: T) -> T
    where
        T: std::ops::Add<Output = T> + std::ops::Sub<Output = T>,
    {
        match self {
            Self::Increment => current + delta,
            Self::Decrement => current - delta,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) enum Failure {
    MissingRecord(String),
    MissingField(String),
    NonNumeric(String),
    NonPositive,
    Limit { field: String, direction: Direction, bound: String },
}

impl Failure {
    pub(crate) fn response(&self, family: Family, commit_record: Option<&str>) -> Result<Response> {
        let tables = family == Family::Tables;
        let field_type = if tables { "Column" } else { "Attribute" };
        let record_type = if tables { "Row" } else { "Document" };
        let record_missing = if tables { "row_not_found" } else { "document_not_found" };
        match self {
            Self::MissingRecord(id) => http::error(
                404,
                record_missing,
                &format!("{record_type} with the requested ID '{id}' could not be found."),
            ),
            Self::MissingField(_) if let Some(record) = commit_record => {
                Self::MissingRecord(record.to_owned()).response(family, None)
            }
            Self::MissingField(field) => http::error(
                404,
                if tables { "column_not_found" } else { "attribute_not_found" },
                &format!("{field_type} with the requested key '{field}' could not be found."),
            ),
            Self::NonNumeric(field) => {
                http::error(400, "attribute_type_invalid", &format!("{field_type} \"{field}\" is not a number"))
            }
            Self::NonPositive => {
                http::error(400, "general_argument_invalid", "Value must be numeric and greater than 0")
            }
            Self::Limit { field, direction, bound } => {
                let name = direction.limit_name();
                if commit_record.is_some() {
                    http::error(
                        400,
                        "attribute_limit_exceeded",
                        &format!("Attribute value exceeds {name} limit: {bound}"),
                    )
                } else {
                    http::error(
                        400,
                        if tables { "column_limit_exceeded" } else { "attribute_limit_exceeded" },
                        &format!("{field_type} \"{field}\" has reached the {name} value of {bound}"),
                    )
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Domain {
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64 },
    Dynamic,
}

pub(super) struct Change<'a> {
    pub field: &'a str,
    pub direction: Direction,
    pub amount: &'a Number,
    pub bound: Option<&'a Number>,
}

pub(crate) const DECIMAL_RADIX: i64 = 1_000_000_000;

pub(crate) fn decimal_parts(value: i128) -> [i64; 2] {
    let radix = i128::from(DECIMAL_RADIX);
    // A value beyond these limits cannot return to the signed range in one operation.
    [value.div_euclid(radix).clamp(-40 * radix, 40 * radix) as i64, value.rem_euclid(radix) as i64]
}

#[derive(Serialize)]
pub(crate) struct Replay<'a> {
    field: &'a str,
    direction: Direction,
    #[serde(flatten)]
    operation: ReplayOperation,
}

#[derive(Serialize)]
#[serde(tag = "domain", rename_all = "snake_case")]
enum ReplayOperation {
    Invalid { error: Failure },
    Integer { step: [i64; 2], lower: Limit<[i64; 2]>, upper: Limit<[i64; 2]> },
    Float { delta: f64, lower: Limit<f64>, upper: Limit<f64> },
    Dynamic { delta: f64, step: Option<[i64; 2]>, bound: Option<Limit<f64>>, exact_bound: Option<[i64; 2]> },
}

#[derive(Serialize)]
struct Limit<T> {
    value: T,
    label: String,
}

impl Change<'_> {
    pub fn positive(&self) -> bool {
        self.amount.as_f64().is_some_and(|amount| amount > 0.0)
    }

    pub fn apply(&self, domain: Domain, current: Option<&Value>) -> std::result::Result<Option<Value>, Failure> {
        if !self.positive() {
            return Err(Failure::NonPositive);
        }
        let not_numeric = || Failure::NonNumeric(self.field.to_owned());
        let limit = |direction, bound: String| Failure::Limit { field: self.field.to_owned(), direction, bound };
        let delta = self.amount.as_f64().ok_or_else(not_numeric)?;
        match domain {
            Domain::Integer { min, max } => {
                let amount = self.integer_amount(delta);
                if amount == 0 {
                    return Ok(None);
                }
                let previous = match current.filter(|value| !value.is_null()) {
                    Some(Value::Number(number)) => integer(number).ok_or_else(not_numeric)?,
                    Some(Value::String(value)) => value
                        .parse::<i128>()
                        .ok()
                        .filter(|value| i64::try_from(*value).is_ok())
                        .ok_or_else(not_numeric)?,
                    Some(_) => return Err(not_numeric()),
                    None => 0,
                };
                let (min, max) = self.integer_bounds(min, max);
                let next = match self.direction {
                    Direction::Increment => previous.saturating_add(amount),
                    Direction::Decrement => previous.saturating_sub(amount),
                };
                if next > max {
                    return Err(limit(Direction::Increment, max.to_string()));
                }
                if next < min {
                    return Err(limit(Direction::Decrement, min.to_string()));
                }
                Ok(Some(Value::from(i64::try_from(next).map_err(|_| not_numeric())?)))
            }
            Domain::Float { min, max } => {
                let previous = current.filter(|value| !value.is_null()).map_or(Some(0.0), Value::as_f64);
                let next = self.direction.add(previous.ok_or_else(not_numeric)?, delta);
                let (min, max) = self.float_bounds(min, max);
                if next > max {
                    return Err(limit(Direction::Increment, max.to_string()));
                }
                if next < min {
                    return Err(limit(Direction::Decrement, min.to_string()));
                }
                Ok(Some(Value::Number(Number::from_f64(next).ok_or_else(not_numeric)?)))
            }
            Domain::Dynamic => {
                if current.is_some_and(|value| !value.is_number()) {
                    return Err(not_numeric());
                }
                let next = self.preview(current).ok_or_else(not_numeric)?;
                if let Some(bound) = self.bound {
                    let exceeds = match (integer(&next), integer(bound)) {
                        (Some(next), Some(bound)) => self.exceeds(next, bound),
                        _ => self
                            .exceeds(next.as_f64().ok_or_else(not_numeric)?, bound.as_f64().ok_or_else(not_numeric)?),
                    };
                    if exceeds {
                        return Err(limit(self.direction, bound.to_string()));
                    }
                }
                Ok(Some(Value::Number(next)))
            }
        }
    }

    pub fn preview(&self, current: Option<&Value>) -> Option<Number> {
        let zero = Number::from(0);
        let previous = match current {
            Some(Value::Number(number)) => number,
            Some(Value::String(value)) => return self.preview(Some(&Value::Number(value.parse().ok()?))),
            None | Some(Value::Null) => &zero,
            _ => return None,
        };
        if let (Some(previous), Some(change)) = (integer(previous), integer(self.amount))
            && let Ok(next) = i64::try_from(self.direction.add(previous, change))
        {
            return Some(Number::from(next));
        }
        Number::from_f64(self.direction.add(previous.as_f64()?, self.amount.as_f64()?))
    }

    pub(super) fn replay(&self, domain: &std::result::Result<Domain, Failure>) -> Replay<'_> {
        let operation = match self.amount.as_f64().filter(|amount| *amount > 0.0) {
            None => ReplayOperation::Invalid { error: Failure::NonPositive },
            Some(delta) => match *domain {
                Err(ref error) => ReplayOperation::Invalid { error: error.clone() },
                Ok(Domain::Integer { min, max }) => {
                    let (min, max) = self.integer_bounds(min, max);
                    ReplayOperation::Integer {
                        step: decimal_parts(self.direction.add(0, self.integer_amount(delta))),
                        lower: Limit { value: decimal_parts(min), label: min.to_string() },
                        upper: Limit { value: decimal_parts(max), label: max.to_string() },
                    }
                }
                Ok(Domain::Float { min, max }) => {
                    let (min, max) = self.float_bounds(min, max);
                    ReplayOperation::Float {
                        delta: self.direction.add(0.0, delta),
                        lower: Limit { value: min, label: min.to_string() },
                        upper: Limit { value: max, label: max.to_string() },
                    }
                }
                Ok(Domain::Dynamic) => ReplayOperation::Dynamic {
                    delta: self.direction.add(0.0, delta),
                    step: integer(self.amount).map(|amount| decimal_parts(self.direction.add(0, amount))),
                    bound: self
                        .bound
                        .and_then(|bound| bound.as_f64().map(|value| Limit { value, label: bound.to_string() })),
                    exact_bound: self.bound.and_then(integer).map(decimal_parts),
                },
            },
        };
        Replay { field: self.field, direction: self.direction, operation }
    }

    fn integer_amount(&self, delta: f64) -> i128 {
        integer(self.amount).unwrap_or_else(|| delta.round() as i128)
    }

    fn integer_bounds(&self, min: i64, max: i64) -> (i128, i128) {
        let (min, max) = (i128::from(min), i128::from(max));
        let Some(bound) = self.bound else { return (min, max) };
        let bound = integer(bound).unwrap_or_else(|| {
            let bound = bound.as_f64().unwrap_or_default();
            match self.direction {
                Direction::Increment => bound.floor() as i128,
                Direction::Decrement => bound.ceil() as i128,
            }
        });
        match self.direction {
            Direction::Increment => (min, max.min(bound)),
            Direction::Decrement => (min.max(bound), max),
        }
    }

    fn float_bounds(&self, min: f64, max: f64) -> (f64, f64) {
        match (self.direction, self.bound.and_then(Number::as_f64)) {
            (Direction::Increment, Some(bound)) => (min, max.min(bound)),
            (Direction::Decrement, Some(bound)) => (min.max(bound), max),
            _ => (min, max),
        }
    }

    fn exceeds<T: PartialOrd>(&self, next: T, bound: T) -> bool {
        match self.direction {
            Direction::Increment => next > bound,
            Direction::Decrement => next < bound,
        }
    }
}

fn integer(number: &Number) -> Option<i128> {
    number.as_i64().map(i128::from).or_else(|| number.as_u64().map(i128::from))
}
