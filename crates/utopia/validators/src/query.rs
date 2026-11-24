//! The checks `utopia-php/database`'s query validators make: `Query\Filter`, `Query\Limit`,
//! `Query\Offset`, `Query\Cursor`, `Query\Order` and `Query\Select`, and the operators
//! `utopia-php/query` names.
//!
//! The wire form stays with the caller: the Worker decodes query JSON with `serde_json`, the
//! PHP extension holds `Utopia\Database\Query` objects, and both map to [`Query`] here. What
//! is shared is the decision and, above all, the message, which clients read as
//! `Invalid query: <message>`.

use std::cmp::Ordering;

use php_std::datetime::{DateTime as PhpDateTime, TzInfo};

use crate::scalar::{Integer, number_le, range_description, range_number};
use crate::text::chars;
use crate::{Json, Message, Number, decimal};

/// Every `Utopia\Query\Method`, in the enum's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Method {
    Equal,
    NotEqual,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    Contains,
    ContainsAny,
    NotContains,
    Search,
    NotSearch,
    IsNull,
    IsNotNull,
    Between,
    NotBetween,
    StartsWith,
    NotStartsWith,
    EndsWith,
    NotEndsWith,
    Regex,
    Exists,
    NotExists,
    Crosses,
    NotCrosses,
    DistanceEqual,
    DistanceNotEqual,
    DistanceGreaterThan,
    DistanceLessThan,
    Intersects,
    NotIntersects,
    Overlaps,
    NotOverlaps,
    Touches,
    NotTouches,
    VectorDot,
    VectorCosine,
    VectorEuclidean,
    Select,
    OrderDesc,
    OrderAsc,
    OrderRandom,
    Limit,
    Offset,
    CursorAfter,
    CursorBefore,
    And,
    Or,
    ContainsAll,
    ElemMatch,
    Relationship,
    Count,
    CountDistinct,
    Sum,
    Avg,
    Min,
    Max,
    Stddev,
    StddevPop,
    StddevSamp,
    Variance,
    VarPop,
    VarSamp,
    BitAnd,
    BitOr,
    BitXor,
    GroupBy,
    GroupByTimeBucket,
    Having,
    Distinct,
    Join,
    LeftJoin,
    RightJoin,
    CrossJoin,
    FullOuterJoin,
    NaturalJoin,
    On,
    Union,
    UnionAll,
    JsonContains,
    JsonNotContains,
    JsonOverlaps,
    JsonPath,
    OrderVectorDistance,
    Covers,
    NotCovers,
    SpatialEquals,
    NotSpatialEquals,
    Raw,
}

impl Method {
    /// The method named `name` (`Method::from()`), `None` when no method has that name.
    pub fn from_name(name: &[u8]) -> Option<Self> {
        ALL.iter().copied().find(|method| method.as_str().as_bytes() == name)
    }

    /// `Method::value`.
    pub fn as_str(self) -> &'static str {
        NAMES[self as usize]
    }

    /// `Method::isAggregate()`.
    pub fn is_aggregate(self) -> bool {
        matches!(
            self,
            Method::Count
                | Method::CountDistinct
                | Method::Sum
                | Method::Avg
                | Method::Min
                | Method::Max
                | Method::Stddev
                | Method::StddevPop
                | Method::StddevSamp
                | Method::Variance
                | Method::VarPop
                | Method::VarSamp
                | Method::BitAnd
                | Method::BitOr
                | Method::BitXor
        )
    }

    /// `Method::isJoin()`.
    pub fn is_join(self) -> bool {
        matches!(
            self,
            Method::Join
                | Method::LeftJoin
                | Method::RightJoin
                | Method::CrossJoin
                | Method::FullOuterJoin
                | Method::NaturalJoin
        )
    }

    /// `Method::isSpatial()`.
    pub fn is_spatial(self) -> bool {
        matches!(
            self,
            Method::Crosses
                | Method::NotCrosses
                | Method::DistanceEqual
                | Method::DistanceNotEqual
                | Method::DistanceGreaterThan
                | Method::DistanceLessThan
                | Method::Intersects
                | Method::NotIntersects
                | Method::Overlaps
                | Method::NotOverlaps
                | Method::Touches
                | Method::NotTouches
                | Method::Covers
                | Method::NotCovers
                | Method::SpatialEquals
                | Method::NotSpatialEquals
        )
    }

    /// `Method::isVector()`.
    pub fn is_vector(self) -> bool {
        matches!(self, Method::VectorDot | Method::VectorCosine | Method::VectorEuclidean)
    }

    /// `Method::isNested()`.
    pub fn is_nested(self) -> bool {
        matches!(
            self,
            Method::And
                | Method::Or
                | Method::ElemMatch
                | Method::Relationship
                | Method::Having
                | Method::Union
                | Method::UnionAll
        )
    }

    /// Whether `Query::groupByType()` groups the method among the filters: everything it does
    /// not classify otherwise. A relationship query shapes documents instead, so it is not one.
    pub fn groups_as_filter(self) -> bool {
        !(matches!(self, Method::OrderAsc | Method::OrderDesc | Method::OrderRandom | Method::OrderVectorDistance)
            || matches!(self, Method::Limit | Method::Offset | Method::CursorAfter | Method::CursorBefore)
            || matches!(self, Method::Select | Method::Distinct | Method::GroupBy | Method::GroupByTimeBucket)
            || matches!(self, Method::Having | Method::Relationship | Method::On)
            || matches!(self, Method::Union | Method::UnionAll)
            || self.is_aggregate()
            || self.is_join())
    }

    /// Whether the method is one of the four distance filters, which hold a
    /// `[geometry, distance, meters]` tuple.
    fn is_distance(self) -> bool {
        matches!(
            self,
            Method::DistanceEqual | Method::DistanceNotEqual | Method::DistanceGreaterThan | Method::DistanceLessThan
        )
    }
}

/// Every method, in [`Method`]'s declaration order.
const ALL: [Method; 88] = [
    Method::Equal,
    Method::NotEqual,
    Method::LessThan,
    Method::LessThanEqual,
    Method::GreaterThan,
    Method::GreaterThanEqual,
    Method::Contains,
    Method::ContainsAny,
    Method::NotContains,
    Method::Search,
    Method::NotSearch,
    Method::IsNull,
    Method::IsNotNull,
    Method::Between,
    Method::NotBetween,
    Method::StartsWith,
    Method::NotStartsWith,
    Method::EndsWith,
    Method::NotEndsWith,
    Method::Regex,
    Method::Exists,
    Method::NotExists,
    Method::Crosses,
    Method::NotCrosses,
    Method::DistanceEqual,
    Method::DistanceNotEqual,
    Method::DistanceGreaterThan,
    Method::DistanceLessThan,
    Method::Intersects,
    Method::NotIntersects,
    Method::Overlaps,
    Method::NotOverlaps,
    Method::Touches,
    Method::NotTouches,
    Method::VectorDot,
    Method::VectorCosine,
    Method::VectorEuclidean,
    Method::Select,
    Method::OrderDesc,
    Method::OrderAsc,
    Method::OrderRandom,
    Method::Limit,
    Method::Offset,
    Method::CursorAfter,
    Method::CursorBefore,
    Method::And,
    Method::Or,
    Method::ContainsAll,
    Method::ElemMatch,
    Method::Relationship,
    Method::Count,
    Method::CountDistinct,
    Method::Sum,
    Method::Avg,
    Method::Min,
    Method::Max,
    Method::Stddev,
    Method::StddevPop,
    Method::StddevSamp,
    Method::Variance,
    Method::VarPop,
    Method::VarSamp,
    Method::BitAnd,
    Method::BitOr,
    Method::BitXor,
    Method::GroupBy,
    Method::GroupByTimeBucket,
    Method::Having,
    Method::Distinct,
    Method::Join,
    Method::LeftJoin,
    Method::RightJoin,
    Method::CrossJoin,
    Method::FullOuterJoin,
    Method::NaturalJoin,
    Method::On,
    Method::Union,
    Method::UnionAll,
    Method::JsonContains,
    Method::JsonNotContains,
    Method::JsonOverlaps,
    Method::JsonPath,
    Method::OrderVectorDistance,
    Method::Covers,
    Method::NotCovers,
    Method::SpatialEquals,
    Method::NotSpatialEquals,
    Method::Raw,
];

/// `Method::value` for each variant, in [`ALL`]'s order.
const NAMES: [&str; 88] = [
    "equal",
    "notEqual",
    "lessThan",
    "lessThanEqual",
    "greaterThan",
    "greaterThanEqual",
    "contains",
    "containsAny",
    "notContains",
    "search",
    "notSearch",
    "isNull",
    "isNotNull",
    "between",
    "notBetween",
    "startsWith",
    "notStartsWith",
    "endsWith",
    "notEndsWith",
    "regex",
    "exists",
    "notExists",
    "crosses",
    "notCrosses",
    "distanceEqual",
    "distanceNotEqual",
    "distanceGreaterThan",
    "distanceLessThan",
    "intersects",
    "notIntersects",
    "overlaps",
    "notOverlaps",
    "touches",
    "notTouches",
    "vectorDot",
    "vectorCosine",
    "vectorEuclidean",
    "select",
    "orderDesc",
    "orderAsc",
    "orderRandom",
    "limit",
    "offset",
    "cursorAfter",
    "cursorBefore",
    "and",
    "or",
    "containsAll",
    "elemMatch",
    "relationship",
    "count",
    "countDistinct",
    "sum",
    "avg",
    "min",
    "max",
    "stddev",
    "stddevPop",
    "stddevSamp",
    "variance",
    "varPop",
    "varSamp",
    "bitAnd",
    "bitOr",
    "bitXor",
    "groupBy",
    "groupByTimeBucket",
    "having",
    "distinct",
    "join",
    "leftJoin",
    "rightJoin",
    "crossJoin",
    "fullOuterJoin",
    "naturalJoin",
    "on",
    "union",
    "unionAll",
    "jsonContains",
    "jsonNotContains",
    "jsonOverlaps",
    "jsonPath",
    "orderVectorDistance",
    "covers",
    "notCovers",
    "spatialEquals",
    "notSpatialEquals",
    "raw",
];

/// One attribute of the collection a query runs against, as the filter validators read it:
/// an `Attribute` document's `key`, `type`, `array`, `size` and `signed`, and whether its
/// `filters` hold `encrypt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column<'a> {
    /// The attribute key.
    pub key: &'a [u8],
    /// Its `ColumnType` value (`string`, `integer`, ...).
    pub kind: &'a [u8],
    /// Whether the attribute holds a list.
    pub array: bool,
    /// Its declared size; the filter validators default an integer's to 4 and a vector's to 0.
    pub size: i64,
    /// Its declared signedness.
    pub signed: bool,
    /// Whether values are stored encrypted (`filters` holds `encrypt`), which no filter may name.
    pub encrypted: bool,
    /// Whether the collection's table holds a column for it (`Collection::columns()`), which an
    /// order needs. `true` for every attribute but a relationship that stores its ids elsewhere.
    pub holds_column: bool,
}

impl<'a> Column<'a> {
    /// A plain attribute of `kind`, not array, signed, storing a column and not encrypted.
    pub const fn new(key: &'a [u8], kind: &'a [u8]) -> Self {
        Self { key, kind, array: false, size: 0, signed: true, encrypted: false, holds_column: true }
    }
}

/// The attributes of a collection, by key.
#[derive(Debug, Clone, Copy, Default)]
pub struct Schema<'a> {
    /// Its attributes.
    pub columns: &'a [Column<'a>],
}

impl<'a> Schema<'a> {
    /// A schema of `columns`.
    pub const fn new(columns: &'a [Column<'a>]) -> Self {
        Self { columns }
    }

    /// The attribute named `key`.
    pub fn find(&self, key: &[u8]) -> Option<&'a Column<'a>> {
        self.columns.iter().find(|column| column.key == key)
    }
}

/// One value of a query: a JSON value, or a nested query under `and`, `or` or `elemMatch`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Operand<'a> {
    /// A JSON value.
    Value(Json<'a>),
    /// A nested query.
    Query(Query<'a>),
}

/// A query the validators check: its method, attribute and values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Query<'a> {
    /// `getMethod()`.
    pub method: Method,
    /// `getAttribute()`, `''` when it has none.
    pub attribute: &'a [u8],
    /// `getValues()`.
    pub values: &'a [Operand<'a>],
}

impl<'a> Query<'a> {
    /// `getValue()` when the query holds plain values: the first one, `None` for a nested query.
    pub fn first_value(&self) -> Option<Json<'a>> {
        match self.values.first()? {
            Operand::Value(value) => Some(*value),
            Operand::Query(_) => None,
        }
    }

    /// `getValues()` as plain values, `None` when one of them is a nested query.
    pub fn plain_values(&self) -> Option<Vec<Json<'a>>> {
        self.values
            .iter()
            .map(|value| match value {
                Operand::Value(value) => Some(*value),
                Operand::Query(_) => None,
            })
            .collect()
    }
}

/// What `Filter` is constructed with: the value cap, the type of the id attribute and whether
/// unsigned 64-bit integers can be stored.
#[derive(Debug, Clone, Copy)]
pub struct FilterRules<'a> {
    /// `$maxValuesCount`.
    pub max_values: usize,
    /// `$idAttributeType`, the `ColumnType` a `ColumnType::Id` attribute is checked against.
    pub id_kind: &'a [u8],
    /// `$supportUnsignedBigInt`.
    pub support_unsigned_big_int: bool,
}

impl Default for FilterRules<'_> {
    fn default() -> Self {
        Self { max_values: 5000, id_kind: b"integer", support_unsigned_big_int: true }
    }
}

/// `Filter::isValid()`: the query's method may hold its values, and each value may be stored in
/// the attribute it names.
///
/// The error is the validator's `getDescription()`, which PHP prefixes with `Invalid query: `.
pub fn filter(query: &Query<'_>, schema: &Schema<'_>, rules: FilterRules<'_>) -> Result<(), Message> {
    let method = query.method;
    let capitalized = capitalized(method);

    match method {
        Method::Equal | Method::Contains | Method::ContainsAny | Method::NotContains | Method::ContainsAll => {
            if values_empty(query.values) {
                return Err(message(&capitalized, b" queries require at least one value."));
            }
            filter_values(query, schema, rules)
        }
        Method::Exists | Method::NotExists => {
            if values_empty(query.values) {
                return Err(message(&capitalized, b" queries require at least one value."));
            }
            exists(query, schema)
        }
        Method::NotEqual
        | Method::LessThan
        | Method::LessThanEqual
        | Method::GreaterThan
        | Method::GreaterThanEqual
        | Method::Search
        | Method::NotSearch
        | Method::StartsWith
        | Method::NotStartsWith
        | Method::EndsWith
        | Method::NotEndsWith
        | Method::Regex => {
            if query.values.len() != 1 {
                return Err(message(&capitalized, b" queries require exactly one value."));
            }
            filter_values(query, schema, rules)
        }
        Method::Between | Method::NotBetween => {
            if query.values.len() != 2 {
                return Err(message(&capitalized, b" queries require exactly two values."));
            }
            filter_values(query, schema, rules)
        }
        Method::IsNull | Method::IsNotNull => filter_values(query, schema, rules),
        Method::VectorDot | Method::VectorCosine | Method::VectorEuclidean => {
            let attribute = resolve(query.attribute, schema)?;
            if attribute.column.kind != b"vector" {
                return Err(b"Vector queries can only be used on vector attributes".to_vec());
            }
            if query.values.len() != 1 {
                return Err(message(&capitalized, b" queries require exactly one vector value."));
            }
            filter_values(query, schema, rules)
        }
        Method::And | Method::Or => logical(query, schema, rules),
        Method::ElemMatch => Err(b"elemMatch is not supported by the database".to_vec()),
        _ if method.is_distance() => {
            distance(query)?;
            filter_values(query, schema, rules)
        }
        _ if method.is_spatial() => {
            if values_empty(query.values) {
                return Err(message(&capitalized, b" queries require at least one value."));
            }
            filter_values(query, schema, rules)
        }
        _ => Err(default_message()),
    }
}

/// `$this->message` for an empty answer: PHP leaves the default `Invalid query` in place.
fn default_message() -> Message {
    b"Invalid query".to_vec()
}

fn message(prefix: &[u8], suffix: &[u8]) -> Message {
    let mut out = prefix.to_vec();
    out.extend_from_slice(suffix);
    out
}

/// `ucfirst($method->value)`.
fn capitalized(method: Method) -> Vec<u8> {
    let name = method.as_str().as_bytes();
    let mut out = name.to_vec();
    if let Some(first) = out.first_mut() {
        first.make_ascii_uppercase();
    }
    out
}

/// `Filter::isEmpty()`: no values, or a single empty array.
fn values_empty(values: &[Operand<'_>]) -> bool {
    match values {
        [] => true,
        [Operand::Value(value)] => value.is_empty_array(),
        _ => false,
    }
}

fn logical(query: &Query<'_>, schema: &Schema<'_>, rules: FilterRules<'_>) -> Result<(), Message> {
    let capitalized = capitalized(query.method);
    if query.values.len() != query.values.iter().filter(|value| matches!(value, Operand::Query(_))).count()
        || query.values.iter().any(|value| match value {
            Operand::Query(nested) => !nested.method.groups_as_filter(),
            Operand::Value(_) => true,
        })
    {
        return Err(message(&capitalized, b" queries can only contain filter queries"));
    }
    if query.values.len() < 2 {
        return Err(message(&capitalized, b" queries require at least two queries"));
    }
    for value in query.values {
        if let Operand::Query(nested) = value {
            filter(nested, schema, rules)?;
        }
    }
    Ok(())
}

/// `Filter::isValidExists()`.
fn exists(query: &Query<'_>, schema: &Schema<'_>) -> Result<(), Message> {
    let capitalized = capitalized(query.method);

    if !query.attribute.is_empty() {
        resolve(query.attribute, schema)?;
    }

    for value in query.values {
        let attribute = match value {
            Operand::Value(Json::Str(attribute)) if !attribute.is_empty() => *attribute,
            _ => return Err(message(&capitalized, b" queries take attribute names")),
        };

        let resolved = resolve(attribute, schema)?;
        if resolved.column.kind == b"relationship" && !resolved.column.holds_column {
            return Err(b"Cannot query on virtual relationship attribute".to_vec());
        }

        if attribute.contains(&b'.') && schema.find(attribute).is_none() {
            let mut message = capitalized.clone();
            message.extend_from_slice(b" queries take attributes of the collection or of a join alias: ");
            message.extend_from_slice(attribute);
            return Err(message);
        }
    }

    Ok(())
}

/// `Filter::isValidDistance()`.
fn distance(query: &Query<'_>) -> Result<(), Message> {
    let [Operand::Value(Json::List(tuple))] = query.values else {
        return Err(b"Distance query requires [[geometry, distance]] parameters".to_vec());
    };
    let [geometry, distance, meters] = *tuple else {
        return Err(b"Distance query requires [[geometry, distance]] parameters".to_vec());
    };

    match geometry {
        Json::Str(wkt) => {
            if !wkt_well_formed(wkt) {
                return Err(
                    b"Distance query requires a geometry as coordinates or WKT: Geometry must be a point [x, y], a list of points or a list of rings of points"
                        .to_vec(),
                );
            }
        }
        geometry => {
            if let Err(detail) = geometry_error(*geometry) {
                let mut message = b"Distance query requires a geometry as coordinates or WKT: ".to_vec();
                message.extend_from_slice(detail.as_bytes());
                return Err(message);
            }
        }
    }

    if !distance.is_numeric() || !distance.as_f64().is_some_and(f64::is_finite) {
        return Err(b"Distance query requires a finite distance".to_vec());
    }

    if !matches!(meters, Json::Bool(_)) {
        return Err(b"Distance query requires a boolean meters flag".to_vec());
    }

    Ok(())
}

/// The attribute a filter names, once a dotted path has been resolved to its base.
struct Resolved<'s, 'a> {
    column: &'s Column<'a>,
    /// The name messages use: the base attribute for a dotted path (`author.age` reports
    /// `author`), the attribute itself otherwise.
    attribute: &'a [u8],
    /// Whether the path names a key inside an object attribute.
    dotted_on_object: bool,
}

/// `Filter::isValidAttribute()`: the attribute exists, is not encrypted, and a dotted path goes
/// through a relationship or an object.
fn resolve<'s, 'a>(attribute: &'a [u8], schema: &'s Schema<'a>) -> Result<Resolved<'s, 'a>, Message> {
    if let Some(column) = schema.find(attribute) {
        if column.encrypted {
            let mut message = b"Cannot query encrypted attribute: ".to_vec();
            message.extend_from_slice(attribute);
            return Err(message);
        }
        return Ok(Resolved {
            column,
            attribute,
            dotted_on_object: attribute.contains(&b'.') && column.kind == b"object",
        });
    }

    let Some(dot) = attribute.iter().position(|byte| *byte == b'.') else {
        let mut message = b"Attribute not found in schema: ".to_vec();
        message.extend_from_slice(attribute);
        return Err(message);
    };

    let base = &attribute[..dot];
    let Some(column) = schema.find(base) else {
        let mut message = b"Attribute not found in schema: ".to_vec();
        message.extend_from_slice(base);
        return Err(message);
    };

    if column.kind == b"object" && !object_path(attribute) {
        let mut message = b"Invalid object path \"".to_vec();
        message.extend_from_slice(attribute);
        message.extend_from_slice(
            b"\": Object path keys must be non-empty and contain only a-z, A-Z, 0-9, underscore and hyphen",
        );
        return Err(message);
    }

    if column.kind != b"object" && column.kind != b"relationship" {
        let mut message = b"Cannot query nested attribute on: ".to_vec();
        message.extend_from_slice(base);
        return Err(message);
    }

    Ok(Resolved { column, attribute: base, dotted_on_object: column.kind == b"object" })
}

/// `ObjectPath::isValid()`: every dot-separated key is non-empty and made of `A-Z a-z 0-9 _ -`.
fn object_path(attribute: &[u8]) -> bool {
    attribute.split(|byte| *byte == b'.').all(|part| {
        !part.is_empty() && part.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

/// `Filter::isValidAttributeAndValues()`.
fn filter_values(query: &Query<'_>, schema: &Schema<'_>, rules: FilterRules<'_>) -> Result<(), Message> {
    let resolved = resolve(query.attribute, schema)?;
    let attribute = resolved.attribute;

    // A nested query on a relationship is validated on the related collection.
    if resolved.column.kind == b"relationship" && attribute != query.attribute {
        return Ok(());
    }

    if query.values.len() > rules.max_values {
        let mut message = b"Query on attribute has greater than ".to_vec();
        decimal(rules.max_values as i64, &mut message);
        message.extend_from_slice(b" values: ");
        message.extend_from_slice(attribute);
        return Err(message);
    }

    let method = query.method;
    let kind = resolved.column.kind;

    if method.is_spatial() && !matches!(kind, b"point" | b"linestring" | b"polygon") {
        let mut message = b"Spatial query \"".to_vec();
        message.extend_from_slice(method.as_str().as_bytes());
        message.extend_from_slice(b"\" cannot be applied on non-spatial attribute: ");
        message.extend_from_slice(attribute);
        return Err(message);
    }

    for value in query.values {
        let Operand::Value(value) = value else {
            return Err(default_message());
        };
        let value = *value;

        // An object attribute holds the whole object for a containment query, whatever the
        // value looks like; a dotted path into one is a string.
        if kind == b"object" && !resolved.dotted_on_object {
            continue;
        }

        if value.is_array() {
            match kind {
                b"point" | b"linestring" | b"polygon" => {
                    if method.is_distance() {
                        continue;
                    }
                    if let Err(detail) = geometry_error(value) {
                        let mut message = b"Invalid spatial data for attribute \"".to_vec();
                        message.extend_from_slice(attribute);
                        message.extend_from_slice(b"\": ");
                        message.extend_from_slice(detail.as_bytes());
                        return Err(message);
                    }
                    continue;
                }
                b"vector" => {
                    let Some(items) = value.items() else {
                        return Err(b"Vector query value must be an array".to_vec());
                    };
                    if items.iter().any(|item| !item.is_numeric()) {
                        return Err(b"Vector query value must contain only numeric values".to_vec());
                    }
                    let size = usize::try_from(resolved.column.size).unwrap_or(0);
                    if items.len() != size {
                        let mut message = b"Vector query value must have ".to_vec();
                        decimal(resolved.column.size, &mut message);
                        message.extend_from_slice(b" elements");
                        return Err(message);
                    }
                    continue;
                }
                _ => {}
            }
        } else if matches!(kind, b"point" | b"linestring" | b"polygon") {
            return Err(b"Spatial data must be an array".to_vec());
        }

        if !valid_value(kind, resolved.column, rules, value) {
            let mut message = b"Query value is invalid for attribute \"".to_vec();
            message.extend_from_slice(attribute);
            message.extend_from_slice(b"\"");
            return Err(message);
        }
    }

    if kind == b"relationship" && !resolved.column.holds_column {
        return Err(b"Cannot query on virtual relationship attribute".to_vec());
    }

    let array = resolved.column.array;
    if !array
        && matches!(method, Method::Contains | Method::ContainsAny | Method::ContainsAll | Method::NotContains)
        && !matches!(kind, b"string" | b"varchar" | b"text" | b"mediumtext" | b"longtext")
        && kind != b"object"
        && !matches!(kind, b"point" | b"linestring" | b"polygon")
    {
        let mut message = b"Cannot query ".to_vec();
        message.extend_from_slice(if method == Method::NotContains { b"notContains" } else { b"contains" });
        message.extend_from_slice(b" on attribute \"");
        message.extend_from_slice(attribute);
        message.extend_from_slice(b"\" because it is not an array, string, or object.");
        return Err(message);
    }

    if array
        && !matches!(
            method,
            Method::Contains
                | Method::ContainsAny
                | Method::ContainsAll
                | Method::NotContains
                | Method::IsNull
                | Method::IsNotNull
                | Method::Exists
                | Method::NotExists
        )
    {
        let mut message = b"Cannot query ".to_vec();
        message.extend_from_slice(method.as_str().as_bytes());
        message.extend_from_slice(b" on attribute \"");
        message.extend_from_slice(attribute);
        message.extend_from_slice(b"\" because it is an array.");
        return Err(message);
    }

    if method.is_vector() {
        if kind != b"vector" {
            return Err(b"Vector queries can only be used on vector attributes".to_vec());
        }
        if array {
            return Err(b"Vector queries cannot be used on array attributes".to_vec());
        }
    }

    Ok(())
}

/// `Filter`'s value validator for one attribute type.
fn valid_value(kind: &[u8], column: &Column<'_>, rules: FilterRules<'_>, value: Json<'_>) -> bool {
    match kind {
        b"id" => sequence(rules.id_kind, column.key == b"$sequence", value),
        b"string" | b"varchar" | b"text" | b"mediumtext" | b"longtext" => matches!(value, Json::Str(_)),
        b"integer" => {
            let bits = if column.size >= 8 { 64 } else { 32 };
            let unsigned = !column.signed && bits < 64;
            Integer::new(bits, unsigned).is_ok_and(|integer| integer.accepts(false, value.input()))
        }
        b"biginteger" | b"bigint" => bigint(column.signed, rules.support_unsigned_big_int, value),
        b"float" | b"double" => match value {
            Json::Int(_) | Json::Float(_) => value.as_f64().is_some_and(f64::is_finite),
            _ => false,
        },
        b"boolean" => matches!(value, Json::Bool(_)),
        b"datetime" => datetime_value(match value {
            Json::Str(value) => value,
            _ => return false,
        }),
        b"relationship" => match value {
            Json::Str(value) => chars(value) <= 255,
            _ => false,
        },
        b"object" => matches!(value, Json::Str(_)),
        b"point" | b"linestring" | b"polygon" | b"vector" => true,
        _ => false,
    }
}

/// `Sequence::isValid()`: an id of the configured type, `$sequence` being the primary one.
fn sequence(id_kind: &[u8], primary: bool, value: Json<'_>) -> bool {
    if primary && value.is_empty() {
        return false;
    }
    if value.is_null() {
        return true;
    }
    if !matches!(value, Json::Str(_) | Json::Int(_)) {
        return false;
    }
    if !primary {
        return true;
    }
    match id_kind {
        b"uuid7" => match value {
            Json::Str(value) => uuid7(value),
            _ => false,
        },
        b"integer" => range_number(b"integer", value.input())
            .is_some_and(|number| number_le(Number::Int(1), number) && number_le(number, Number::Int(i64::MAX))),
        _ => false,
    }
}

/// `/^[a-f0-9]{8}-[a-f0-9]{4}-7[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i`.
fn uuid7(value: &[u8]) -> bool {
    let groups: Vec<&[u8]> = value.split(|byte| *byte == b'-').collect();
    let [first, second, third, fourth, fifth] = groups.as_slice() else {
        return false;
    };
    let hex = |bytes: &[u8]| bytes.iter().all(u8::is_ascii_hexdigit);
    first.len() == 8
        && hex(first)
        && second.len() == 4
        && hex(second)
        && third.len() == 4
        && third[0].eq_ignore_ascii_case(&b'7')
        && hex(&third[1..])
        && fourth.len() == 4
        && matches!(fourth[0].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
        && hex(&fourth[1..])
        && fifth.len() == 12
        && hex(fifth)
}

/// `BigInt::isValid()`: an int, or an integer string within the 64-bit range.
fn bigint(signed: bool, support_unsigned_64: bool, value: Json<'_>) -> bool {
    let digits = match value {
        Json::Int(value) => return if signed { true } else { value >= 0 },
        Json::Str(value) => value,
        _ => return false,
    };
    let (negative, digits) = match digits.strip_prefix(b"-") {
        Some(rest) if signed => (true, rest),
        Some(_) => return false,
        None => (false, digits),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let digits = digits.strip_prefix(b"0").map_or(digits, |rest| if rest.is_empty() { b"0".as_slice() } else { rest });
    if negative {
        return compare_digits(digits, b"9223372036854775808") <= Ordering::Equal;
    }
    let max: &[u8] = if signed {
        b"9223372036854775807"
    } else if support_unsigned_64 {
        b"18446744073709551615"
    } else {
        b"9223372036854775807"
    };
    compare_digits(digits, max) <= Ordering::Equal
}

/// Compares two digit strings without leading zeros.
fn compare_digits(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// `Utopia\Database\Validator\Datetime::isValid()` with its default bounds, `0000-01-01` to
/// `9999-12-31`.
pub(crate) fn datetime_value(value: &[u8]) -> bool {
    if value.is_empty() {
        return false;
    }
    let Some(zone) = TzInfo::get("UTC") else {
        return false;
    };
    let Ok(date) = PhpDateTime::new(value, None, &zone) else {
        return false;
    };
    let Some(year) = first_year(value) else {
        return false;
    };
    if !(0..=9999).contains(&year) {
        return false;
    }
    let (Ok(min), Ok(max)) =
        (PhpDateTime::new(b"0000-01-01", None, &zone), PhpDateTime::new(b"9999-12-31", None, &zone))
    else {
        return false;
    };
    date.cmp_time(&min) != Ordering::Less && date.cmp_time(&max) != Ordering::Greater
}

/// `preg_match('/(?<!\d)(\d{4})(?!\d)/', $value, $matches)`: the first standalone run of four
/// digits.
fn first_year(value: &[u8]) -> Option<i64> {
    let digit = |index: usize| value.get(index).is_some_and(u8::is_ascii_digit);
    for start in 0..value.len() {
        if digit(start) && !start.checked_sub(1).is_some_and(digit) {
            let mut end = start;
            while digit(end) {
                end += 1;
            }
            if end - start == 4 {
                let mut year = 0i64;
                for byte in &value[start..end] {
                    year = year * 10 + i64::from(byte - b'0');
                }
                return Some(year);
            }
        }
    }
    None
}

/// The shape checks of `Geometry` and `Spatial`, as `Filter` reports them after
/// `Invalid spatial data for attribute "…": ` and `Distance query requires a geometry as
/// coordinates or WKT: `.
fn geometry_error(value: Json<'_>) -> Result<(), String> {
    let Some(items) = value.items() else {
        return Err(GEOMETRY_DESCRIPTION.to_owned());
    };
    if items.is_empty() {
        return Err(GEOMETRY_DESCRIPTION.to_owned());
    }

    let first = items[0];
    if !first.is_array() {
        return point(items).map_err(|detail| format!("Value must be a valid point: {detail}"));
    }
    if let Json::List(inner) = first
        && inner.first().is_some_and(|item| item.is_array())
    {
        return polygon(value).map_err(|detail| format!("Value must be a valid polygon: {detail}"));
    }
    if items.len() == 1 {
        let Json::List(point_values) = first else {
            return Err(GEOMETRY_DESCRIPTION.to_owned());
        };
        return point(point_values).map_err(|detail| format!("Value must be a valid point: {detail}"));
    }
    linestring(items).map_err(|detail| format!("Value must be a valid linestring: {detail}"))
}

/// `Geometry::getDescription()` before a check names the type.
const GEOMETRY_DESCRIPTION: &str = "Geometry must be a point [x, y], a list of points or a list of rings of points";

/// `Spatial::validatePoint()`'s message, without the type prefix.
fn point(values: &[Json<'_>]) -> Result<(), String> {
    let [x, y] = values else {
        return Err("Point must be an array of two numeric values [x, y]".to_owned());
    };
    let (Some(x), Some(y)) = (x.numeric(), y.numeric()) else {
        return Err("Point coordinates must be numeric values".to_owned());
    };
    coordinates(x.as_f64(), y.as_f64())
}

/// `Spatial::validateLineString()`'s message, without the type prefix.
fn linestring(values: &[Json<'_>]) -> Result<(), String> {
    if values.len() < 2 {
        return Err("LineString must contain at least two points".to_owned());
    }
    for (index, value) in values.iter().enumerate() {
        let Json::List(point_values) = value else {
            return Err("Each point in LineString must be an array of two values [x, y]".to_owned());
        };
        if point_values.len() != 2 {
            return Err("Each point in LineString must be an array of two values [x, y]".to_owned());
        }
        let (Some(x), Some(y)) = (point_values[0].numeric(), point_values[1].numeric()) else {
            return Err("Each point in LineString must have numeric coordinates".to_owned());
        };
        if let Err(detail) = coordinates(x.as_f64(), y.as_f64()) {
            return Err(format!("Invalid coordinates at point #{index}: {detail}"));
        }
    }
    Ok(())
}

/// `Spatial::isValidCoordinate()`'s message.
fn coordinates(x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("Coordinates must be finite numbers".to_owned());
    }
    if !(-180.0..=180.0).contains(&x) {
        return Err(format!("Longitude (x) must be between -180 and 180, got {}", php_std::number::to_string(x)));
    }
    if !(-90.0..=90.0).contains(&y) {
        return Err(format!("Latitude (y) must be between -90 and 90, got {}", php_std::number::to_string(y)));
    }
    Ok(())
}

/// `Spatial::validatePolygon()`'s message, without the type prefix.
fn polygon(value: Json<'_>) -> Result<(), String> {
    let Some(items) = value.items() else {
        return Err("Polygon must contain at least one ring".to_owned());
    };
    if items.is_empty() {
        return Err("Polygon must contain at least one ring".to_owned());
    }
    let single_ring =
        matches!(items[0], Json::List(point) if point.len() == 2 && point.iter().all(|item| item.is_numeric()));
    let rings: Vec<Json<'_>> = if single_ring { vec![value] } else { items.to_vec() };

    for (ring_index, ring) in rings.iter().enumerate() {
        let Some(points) = ring.items() else {
            return Err(format!("Ring #{ring_index} must be an array of points"));
        };
        if points.is_empty() {
            return Err(format!("Ring #{ring_index} must be an array of points"));
        }
        if points.len() < 4 {
            return Err(format!("Ring #{ring_index} must contain at least 4 points to form a closed polygon"));
        }
        for (point_index, point_value) in points.iter().enumerate() {
            let Json::List(point_values) = point_value else {
                return Err(format!(
                    "Point #{point_index} in ring #{ring_index} must be an array of two values [x, y]"
                ));
            };
            if point_values.len() != 2 {
                return Err(format!(
                    "Point #{point_index} in ring #{ring_index} must be an array of two values [x, y]"
                ));
            }
            let (Some(x), Some(y)) = (point_values[0].numeric(), point_values[1].numeric()) else {
                return Err(format!("Coordinates of point #{point_index} in ring #{ring_index} must be numeric"));
            };
            if let Err(detail) = coordinates(x.as_f64(), y.as_f64()) {
                return Err(format!("Invalid coordinates at point #{point_index} in ring #{ring_index}: {detail}"));
            }
        }
        if points.first() != points.last() {
            return Err(format!("Ring #{ring_index} must be closed (first point must equal last point)"));
        }
    }

    Ok(())
}

/// `Spatial::parseWkt()`: well-formed WKT of a point, linestring or polygon.
fn wkt_well_formed(value: &[u8]) -> bool {
    let value = crate::trim(value);
    let Some(open) = value.iter().position(|byte| *byte == b'(') else {
        return false;
    };
    if !value.ends_with(b")") {
        return false;
    }
    let kind = crate::trim(&value[..open]);
    let body = &value[open + 1..value.len() - 1];
    match kind.to_ascii_uppercase().as_slice() {
        b"POINT" => wkt_point(body),
        b"LINESTRING" => body.split(|byte| *byte == b',').all(wkt_point),
        b"POLYGON" => wkt_rings(body),
        _ => false,
    }
}

fn wkt_point(text: &[u8]) -> bool {
    let mut tokens = text.split(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r')).filter(|token| !token.is_empty());
    let (Some(x), Some(y), None) = (tokens.next(), tokens.next(), tokens.next()) else {
        return false;
    };
    numeric(x) && numeric(y)
}

fn wkt_rings(text: &[u8]) -> bool {
    let mut rest = crate::trim(text);
    let mut rings = 0;
    while !rest.is_empty() {
        if !rest.starts_with(b"(") {
            return false;
        }
        let Some(close) = rest.iter().position(|byte| *byte == b')') else {
            return false;
        };
        if !rest[1..close].split(|byte| *byte == b',').all(wkt_point) {
            return false;
        }
        rings += 1;
        rest = crate::trim(&rest[close + 1..]);
        if rest.is_empty() {
            break;
        }
        if !rest.starts_with(b",") {
            return false;
        }
        rest = crate::trim(&rest[1..]);
        if rest.is_empty() {
            return false;
        }
    }
    rings > 0
}

fn numeric(value: &[u8]) -> bool {
    php_std::value::numeric_bytes_ex(value).is_some()
}

/// `Limit::isValid()`: a `limit` query holding a number from 1 to `max`.
pub fn limit(method: Method, max: i64, value: Option<&Operand<'_>>) -> Result<(), Message> {
    if method != Method::Limit {
        let mut message = b"Invalid query method: ".to_vec();
        message.extend_from_slice(method.as_str().as_bytes());
        return Err(message);
    }
    let Some(value) = value.and_then(operand_value) else {
        return Err(b"Invalid limit: Value must be a valid number".to_vec());
    };
    if !value.is_numeric() {
        return Err(b"Invalid limit: Value must be a valid number".to_vec());
    }
    if !range_number(b"integer", value.input())
        .is_some_and(|number| number_le(Number::Int(1), number) && number_le(number, Number::Int(max)))
    {
        let mut message = b"Invalid limit: ".to_vec();
        range_description(Number::Int(1), Number::Int(max), &mut message);
        return Err(message);
    }
    Ok(())
}

/// `Offset::isValid()`: an `offset` query holding a number from 0 to `max`.
pub fn offset(method: Method, max: i64, value: Option<&Operand<'_>>) -> Result<(), Message> {
    if method != Method::Offset {
        let mut message = b"Query method invalid: ".to_vec();
        message.extend_from_slice(method.as_str().as_bytes());
        return Err(message);
    }
    let Some(value) = value.and_then(operand_value) else {
        return Err(b"Invalid offset: Value must be a valid number".to_vec());
    };
    if !value.is_numeric() {
        return Err(b"Invalid offset: Value must be a valid number".to_vec());
    }
    if !range_number(b"integer", value.input())
        .is_some_and(|number| number_le(Number::Int(0), number) && number_le(number, Number::Int(max)))
    {
        let mut message = b"Invalid offset: ".to_vec();
        range_description(Number::Int(0), Number::Int(max), &mut message);
        return Err(message);
    }
    Ok(())
}

fn operand_value<'a>(operand: &Operand<'a>) -> Option<Json<'a>> {
    match operand {
        Operand::Value(value) => Some(*value),
        Operand::Query(_) => None,
    }
}

/// `Cursor::isValid()`: a `cursorAfter`/`cursorBefore` value is a [`uid`](crate::uid).
///
/// The error is the validator's description (`Invalid cursor: <uid description>`).
pub fn cursor(max_length: i64, value: Option<&Operand<'_>>) -> Result<(), Message> {
    let Some(Json::Str(cursor)) = value.and_then(operand_value) else {
        return Err(cursor_uid_error(max_length));
    };
    if !crate::key::uid(max_length, cursor) {
        return Err(cursor_uid_error(max_length));
    }
    Ok(())
}

fn cursor_uid_error(max_length: i64) -> Message {
    let mut message = b"Invalid cursor: ".to_vec();
    crate::key::uid_description(max_length, &mut message);
    message
}

/// `BranchCursor::isValid()`: a `cursorAfter`/`cursorBefore` value is a `Text(256)` string.
pub fn branch_cursor(value: Option<&Operand<'_>>) -> Result<(), Message> {
    let valid = match value.and_then(operand_value) {
        Some(Json::Str(cursor)) => chars(cursor) <= 256,
        _ => false,
    };
    if valid {
        return Ok(());
    }
    let mut message = b"Invalid cursor: ".to_vec();
    crate::text::text_description(256, 0, None, false, &mut message);
    Err(message)
}

/// `Query::groupByType()`'s refusal when a cursor is not a document.
pub fn cursor_document_message(debug_type: &str) -> Message {
    let mut message = b"Invalid query: Invalid cursor: a cursor must be a document, ".to_vec();
    message.extend_from_slice(debug_type.as_bytes());
    message.extend_from_slice(b" given");
    message
}

/// `Order::isValid()` options: whether the adapter supports a random order.
#[derive(Debug, Clone, Copy)]
pub struct OrderRules {
    /// `$supportForOrderRandom`.
    pub order_random: bool,
}

impl Default for OrderRules {
    fn default() -> Self {
        Self { order_random: true }
    }
}

/// `Order::isValid()`: the attribute exists, stores a column, and a dotted path does not go
/// into an attribute of this collection.
pub fn order(query: &Query<'_>, schema: &Schema<'_>, rules: OrderRules) -> Result<(), Message> {
    match query.method {
        Method::OrderAsc | Method::OrderDesc => {
            if let Some(column) = schema.find(query.attribute)
                && !column.holds_column
            {
                let mut message = b"Cannot order by relationship attribute: ".to_vec();
                message.extend_from_slice(query.attribute);
                return Err(message);
            }
            order_attribute(query.attribute, schema)
        }
        Method::OrderRandom if !rules.order_random => Err(b"Random order is not supported by this adapter".to_vec()),
        Method::OrderRandom => Ok(()),
        _ => Err(default_message()),
    }
}

fn order_attribute<'a>(attribute: &'a [u8], schema: &'a Schema<'a>) -> Result<(), Message> {
    let mut attribute = attribute;
    if let Some(dot) = attribute.iter().position(|byte| *byte == b'.')
        && schema.find(attribute).is_none()
    {
        let base = &attribute[..dot];
        if schema.find(base).is_some() {
            let mut message = b"Cannot order by nested attribute: ".to_vec();
            message.extend_from_slice(base);
            return Err(message);
        }
        attribute = base;
    }

    if schema.find(attribute).is_none() {
        let mut message = b"Attribute not found in schema: ".to_vec();
        message.extend_from_slice(attribute);
        return Err(message);
    }

    Ok(())
}

/// The internal attributes a read can select: `Database::internalAttributesFor(false)`.
/// `$tenant` is not one of them but `Select::isValid()` always lets it through.
pub const SELECT_INTERNAL: [&[u8]; 6] =
    [b"$id", b"$sequence", b"$collection", b"$createdAt", b"$updatedAt", b"$permissions"];

/// `Select::isValid()` context: the attributes an aggregation query groups by.
#[derive(Debug, Clone, Copy, Default)]
pub struct SelectRules<'a> {
    /// The `groupBy` values of the query set.
    pub group_by: &'a [&'a [u8]],
    /// Whether the query set holds an aggregate.
    pub aggregates: bool,
}

/// `Select::isValid()`: every selected attribute is a string, unique, and in the schema; in an
/// aggregation query, only the grouped ones.
pub fn select(values: &[Json<'_>], schema: &Schema<'_>, rules: SelectRules<'_>) -> Result<(), Message> {
    if values.is_empty() {
        return Err(b"No attributes selected".to_vec());
    }

    let mut attributes: Vec<&[u8]> = Vec::with_capacity(values.len());
    for value in values {
        match value {
            Json::Str(attribute) => attributes.push(attribute),
            other => {
                let mut message = b"Attribute selection must be a string, got ".to_vec();
                message.extend_from_slice(other.debug_type().as_bytes());
                return Err(message);
            }
        }
    }

    for (index, attribute) in attributes.iter().enumerate() {
        if attributes[..index].contains(attribute) {
            return Err(b"Duplicate attributes selected".to_vec());
        }
    }

    let aggregation = rules.aggregates || !rules.group_by.is_empty();

    for attribute in &attributes {
        let mut resolved = *attribute;
        if let Some(dot) = attribute.iter().position(|byte| *byte == b'.')
            && schema.find(attribute).is_none()
        {
            let alias = &attribute[..dot];
            if !aggregation
                && let Some(definition) = schema.find(alias)
                && definition.kind != b"relationship"
                && definition.kind != b"object"
            {
                let mut message = b"Cannot select nested attribute on: ".to_vec();
                message.extend_from_slice(alias);
                return Err(message);
            }
            resolved = alias;
        }

        if SELECT_INTERNAL.contains(&resolved) || resolved == b"$tenant" {
            continue;
        }

        if resolved != b"*" && schema.find(resolved).is_none() {
            let mut message = b"Attribute not found in schema: ".to_vec();
            message.extend_from_slice(resolved);
            return Err(message);
        }
    }

    if aggregation {
        let mut groups: Vec<Vec<u8>> = rules.group_by.iter().map(|group| group.to_vec()).collect();
        for attribute in &attributes {
            if *attribute == b"*" || relationship_wildcard(attribute, schema) {
                continue;
            }
            let column = attribute.to_vec();
            if !groups.contains(&column) {
                return Err(reject_ungrouped(attribute));
            }
            groups.push(column);
        }
    }

    Ok(())
}

/// `Select::isRelationshipWildcard()`: `key.*` where `key` is a relationship of the collection.
fn relationship_wildcard(attribute: &[u8], schema: &Schema<'_>) -> bool {
    let Some(dot) = attribute.iter().position(|byte| *byte == b'.') else {
        return false;
    };
    &attribute[dot..] == b".*" && schema.find(&attribute[..dot]).is_some_and(|column| column.kind == b"relationship")
}

fn reject_ungrouped(attribute: &[u8]) -> Message {
    let mut message = b"Cannot select \"".to_vec();
    message.extend_from_slice(attribute);
    message.extend_from_slice(b"\": an aggregation query can only select the attributes it groups by");
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLUMNS: [Column<'static>; 9] = [
        Column::new(b"title", b"string"),
        Column { size: 4, ..Column::new(b"score", b"integer") },
        Column { size: 8, ..Column::new(b"count", b"biginteger") },
        Column::new(b"done", b"boolean"),
        Column { holds_column: false, ..Column::new(b"author", b"relationship") },
        Column::new(b"meta", b"object"),
        Column::new(b"location", b"point"),
        Column { size: 3, ..Column::new(b"embedding", b"vector") },
        Column { size: 64, encrypted: true, ..Column::new(b"secret", b"string") },
    ];

    fn schema() -> Schema<'static> {
        Schema::new(&COLUMNS)
    }

    fn error(query: &Query<'_>) -> String {
        String::from_utf8(filter(query, &schema(), FilterRules::default()).unwrap_err()).unwrap()
    }

    fn values<'a>(values: &'a [Json<'a>]) -> Vec<Operand<'a>> {
        values.iter().copied().map(Operand::Value).collect()
    }

    #[test]
    fn methods_round_trip() {
        assert_eq!(ALL.len(), NAMES.len());
        for (index, method) in ALL.iter().enumerate() {
            assert_eq!(method.as_str(), NAMES[index]);
            assert_eq!(Method::from_name(NAMES[index].as_bytes()), Some(*method));
        }
        assert_eq!(Method::from_name(b"nope"), None);
        assert!(Method::Equal.groups_as_filter() && !Method::Limit.groups_as_filter());
        assert!(Method::Contains.groups_as_filter() && Method::Exists.groups_as_filter());
        assert!(!Method::Relationship.groups_as_filter() && !Method::Union.groups_as_filter());
        assert!(Method::Sum.is_aggregate() && Method::Join.is_join());
    }

    #[test]
    fn honours_arity() {
        let none: [Json<'_>; 0] = [];
        let operands = values(&none);
        let query = Query { method: Method::Equal, attribute: b"title", values: &operands };
        assert_eq!(error(&query), "Equal queries require at least one value.");

        let one = values(&[Json::Str(b"a")]);
        let query = Query { method: Method::Between, attribute: b"title", values: &one };
        assert_eq!(error(&query), "Between queries require exactly two values.");

        let two = values(&[Json::Str(b"a"), Json::Str(b"b")]);
        let query = Query { method: Method::NotEqual, attribute: b"title", values: &two };
        assert_eq!(error(&query), "NotEqual queries require exactly one value.");

        let empty_array = values(&[Json::List(&[])]);
        let query = Query { method: Method::Contains, attribute: b"title", values: &empty_array };
        assert_eq!(error(&query), "Contains queries require at least one value.");

        // A query whose method has no rule is `Invalid query` without a message of its own.
        let query = Query { method: Method::Distinct, attribute: b"", values: &operands };
        assert_eq!(error(&query), "Invalid query");
    }

    #[test]
    fn resolves_attributes() {
        let one = values(&[Json::Str(b"a")]);
        let query = Query { method: Method::Equal, attribute: b"nope", values: &one };
        assert_eq!(error(&query), "Attribute not found in schema: nope");

        let query = Query { method: Method::Equal, attribute: b"nope.deep", values: &one };
        assert_eq!(error(&query), "Attribute not found in schema: nope");

        let query = Query { method: Method::Equal, attribute: b"title.deep", values: &one };
        assert_eq!(error(&query), "Cannot query nested attribute on: title");

        let query = Query { method: Method::Equal, attribute: b"author.name", values: &one };
        assert!(filter(&query, &schema(), FilterRules::default()).is_ok());

        let query = Query { method: Method::Equal, attribute: b"meta.a-b", values: &one };
        assert!(filter(&query, &schema(), FilterRules::default()).is_ok());

        let query = Query { method: Method::Equal, attribute: b"meta.a.b c", values: &one };
        assert_eq!(
            error(&query),
            "Invalid object path \"meta.a.b c\": Object path keys must be non-empty and contain only a-z, A-Z, 0-9, underscore and hyphen"
        );

        let query = Query { method: Method::Equal, attribute: b"secret", values: &one };
        assert_eq!(error(&query), "Cannot query encrypted attribute: secret");

        let query = Query { method: Method::Equal, attribute: b"author", values: &one };
        assert_eq!(error(&query), "Cannot query on virtual relationship attribute");
    }

    #[test]
    fn validates_values_against_types() {
        let good = values(&[Json::Int(7)]);
        assert!(
            filter(
                &Query { method: Method::Equal, attribute: b"score", values: &good },
                &schema(),
                FilterRules::default()
            )
            .is_ok()
        );
        let float = values(&[Json::Float(7.5)]);
        assert_eq!(
            error(&Query { method: Method::Equal, attribute: b"score", values: &float }),
            "Query value is invalid for attribute \"score\""
        );
        let text = values(&[Json::Str(b"7")]);
        assert_eq!(
            error(&Query { method: Method::Equal, attribute: b"score", values: &text }),
            "Query value is invalid for attribute \"score\""
        );
        let string = values(&[Json::Str(b"9223372036854775807")]);
        assert!(
            filter(
                &Query { method: Method::Equal, attribute: b"count", values: &string },
                &schema(),
                FilterRules::default()
            )
            .is_ok()
        );
        let overflow = values(&[Json::Str(b"9223372036854775808")]);
        assert_eq!(
            error(&Query { method: Method::Equal, attribute: b"count", values: &overflow }),
            "Query value is invalid for attribute \"count\""
        );
        let boolean = values(&[Json::Bool(true)]);
        assert!(
            filter(
                &Query { method: Method::Equal, attribute: b"done", values: &boolean },
                &schema(),
                FilterRules::default()
            )
            .is_ok()
        );
        let wrong = values(&[Json::Str(b"true")]);
        assert_eq!(
            error(&Query { method: Method::Equal, attribute: b"done", values: &wrong }),
            "Query value is invalid for attribute \"done\""
        );
    }

    #[test]
    fn enforces_array_rules() {
        let one = values(&[Json::Str(b"a")]);
        let query = Query { method: Method::Equal, attribute: b"title", values: &one };
        assert!(filter(&query, &schema(), FilterRules::default()).is_ok());

        // The value validator runs first, so a string on an integer attribute reports that.
        let contains = values(&[Json::Str(b"a")]);
        let query = Query { method: Method::Contains, attribute: b"score", values: &contains };
        assert_eq!(error(&query), "Query value is invalid for attribute \"score\"");

        let flag = values(&[Json::Bool(true)]);
        let query = Query { method: Method::Contains, attribute: b"done", values: &flag };
        assert_eq!(
            error(&query),
            "Cannot query contains on attribute \"done\" because it is not an array, string, or object."
        );
        let not_contains = Query { method: Method::NotContains, attribute: b"done", values: &flag };
        assert_eq!(
            error(&not_contains),
            "Cannot query notContains on attribute \"done\" because it is not an array, string, or object."
        );
    }

    #[test]
    fn caps_values() {
        let many: Vec<Json<'_>> = (0..3).map(|_| Json::Str(b"a")).collect();
        let operands = values(&many);
        let query = Query { method: Method::Equal, attribute: b"title", values: &operands };
        let rules = FilterRules { max_values: 2, ..FilterRules::default() };
        assert_eq!(
            String::from_utf8(filter(&query, &schema(), rules).unwrap_err()).unwrap(),
            "Query on attribute has greater than 2 values: title"
        );
    }

    #[test]
    fn vectors_and_spatial_values() {
        let vector = values(&[Json::List(&[Json::Int(1), Json::Int(2), Json::Int(3)])]);
        assert!(
            filter(
                &Query { method: Method::VectorCosine, attribute: b"embedding", values: &vector },
                &schema(),
                FilterRules::default()
            )
            .is_ok()
        );
        let short = values(&[Json::List(&[Json::Int(1), Json::Int(2)])]);
        assert_eq!(
            String::from_utf8(
                filter(
                    &Query { method: Method::VectorCosine, attribute: b"embedding", values: &short },
                    &schema(),
                    FilterRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Vector query value must have 3 elements"
        );
        let on_text = values(&[Json::List(&[Json::Int(1)])]);
        assert_eq!(
            String::from_utf8(
                filter(
                    &Query { method: Method::VectorCosine, attribute: b"title", values: &on_text },
                    &schema(),
                    FilterRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Vector queries can only be used on vector attributes"
        );

        let point = values(&[Json::List(&[Json::Int(10), Json::Int(20)])]);
        assert!(
            filter(
                &Query { method: Method::Equal, attribute: b"location", values: &point },
                &schema(),
                FilterRules::default()
            )
            .is_ok()
        );
        let outside = values(&[Json::List(&[Json::Int(200), Json::Int(20)])]);
        assert_eq!(
            String::from_utf8(
                filter(
                    &Query { method: Method::Equal, attribute: b"location", values: &outside },
                    &schema(),
                    FilterRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Invalid spatial data for attribute \"location\": Value must be a valid point: Longitude (x) must be between -180 and 180, got 200"
        );
        let not_array = values(&[Json::Str(b"POINT(1 2)")]);
        assert_eq!(
            String::from_utf8(
                filter(
                    &Query { method: Method::Equal, attribute: b"location", values: &not_array },
                    &schema(),
                    FilterRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Spatial data must be an array"
        );
        let non_spatial = values(&[Json::Int(1)]);
        assert_eq!(
            String::from_utf8(
                filter(
                    &Query { method: Method::Crosses, attribute: b"score", values: &non_spatial },
                    &schema(),
                    FilterRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Spatial query \"crosses\" cannot be applied on non-spatial attribute: score"
        );
    }

    #[test]
    fn logical_queries() {
        let nested = [
            Operand::Query(Query { method: Method::Equal, attribute: b"title", values: &[] }),
            Operand::Query(Query { method: Method::Limit, attribute: b"", values: &[] }),
        ];
        let query = Query { method: Method::And, attribute: b"", values: &nested };
        assert_eq!(error(&query), "And queries can only contain filter queries");

        let single = [Operand::Query(Query { method: Method::Equal, attribute: b"title", values: &[] })];
        let query = Query { method: Method::Or, attribute: b"", values: &single };
        assert_eq!(error(&query), "Or queries require at least two queries");
    }

    #[test]
    fn pagination_and_cursors() {
        assert!(limit(Method::Limit, 5000, Some(&Operand::Value(Json::Int(25)))).is_ok());
        assert_eq!(
            String::from_utf8(limit(Method::Limit, 5000, Some(&Operand::Value(Json::Int(0)))).unwrap_err()).unwrap(),
            "Invalid limit: Value must be a valid range between 1 and 5,000"
        );
        assert_eq!(
            String::from_utf8(limit(Method::Limit, 5000, Some(&Operand::Value(Json::Str(b"x")))).unwrap_err()).unwrap(),
            "Invalid limit: Value must be a valid number"
        );
        assert_eq!(
            String::from_utf8(limit(Method::Offset, 5000, Some(&Operand::Value(Json::Int(1)))).unwrap_err()).unwrap(),
            "Invalid query method: offset"
        );
        assert!(offset(Method::Offset, 5000, Some(&Operand::Value(Json::Int(0)))).is_ok());
        assert_eq!(
            String::from_utf8(offset(Method::Offset, 5000, Some(&Operand::Value(Json::Float(1.5)))).unwrap_err())
                .unwrap(),
            "Invalid offset: Value must be a valid range between 0 and 5,000"
        );
        assert_eq!(
            String::from_utf8(offset(Method::Limit, 5000, Some(&Operand::Value(Json::Int(0)))).unwrap_err()).unwrap(),
            "Query method invalid: limit"
        );

        assert!(cursor(36, Some(&Operand::Value(Json::Str(b"a.b-c_d")))).is_ok());
        assert_eq!(
            String::from_utf8(cursor(36, Some(&Operand::Value(Json::Str(b"_a")))).unwrap_err()).unwrap(),
            "Invalid cursor: UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore"
        );
        assert!(branch_cursor(Some(&Operand::Value(Json::Str(b"feature/my branch")))).is_ok());
        assert_eq!(
            String::from_utf8(cursor_document_message("string")).unwrap(),
            "Invalid query: Invalid cursor: a cursor must be a document, string given"
        );
    }

    #[test]
    fn orders_and_selects() {
        assert!(
            order(
                &Query { method: Method::OrderAsc, attribute: b"title", values: &[] },
                &schema(),
                OrderRules::default()
            )
            .is_ok()
        );
        assert_eq!(
            String::from_utf8(
                order(
                    &Query { method: Method::OrderAsc, attribute: b"author", values: &[] },
                    &schema(),
                    OrderRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Cannot order by relationship attribute: author"
        );
        assert_eq!(
            String::from_utf8(
                order(
                    &Query { method: Method::OrderDesc, attribute: b"title.x", values: &[] },
                    &schema(),
                    OrderRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Cannot order by nested attribute: title"
        );
        assert_eq!(
            String::from_utf8(
                order(
                    &Query { method: Method::OrderDesc, attribute: b"nope", values: &[] },
                    &schema(),
                    OrderRules::default()
                )
                .unwrap_err()
            )
            .unwrap(),
            "Attribute not found in schema: nope"
        );
        assert_eq!(
            String::from_utf8(
                order(
                    &Query { method: Method::OrderRandom, attribute: b"", values: &[] },
                    &schema(),
                    OrderRules { order_random: false }
                )
                .unwrap_err()
            )
            .unwrap(),
            "Random order is not supported by this adapter"
        );

        assert!(select(&[Json::Str(b"title"), Json::Str(b"$id")], &schema(), SelectRules::default()).is_ok());
        assert_eq!(
            String::from_utf8(select(&[], &schema(), SelectRules::default()).unwrap_err()).unwrap(),
            "No attributes selected"
        );
        assert_eq!(
            String::from_utf8(
                select(&[Json::Str(b"title"), Json::Str(b"title")], &schema(), SelectRules::default()).unwrap_err()
            )
            .unwrap(),
            "Duplicate attributes selected"
        );
        assert_eq!(
            String::from_utf8(select(&[Json::Int(1)], &schema(), SelectRules::default()).unwrap_err()).unwrap(),
            "Attribute selection must be a string, got int"
        );
        assert_eq!(
            String::from_utf8(select(&[Json::Str(b"nope")], &schema(), SelectRules::default()).unwrap_err()).unwrap(),
            "Attribute not found in schema: nope"
        );
        assert_eq!(
            String::from_utf8(select(&[Json::Str(b"title.x")], &schema(), SelectRules::default()).unwrap_err())
                .unwrap(),
            "Cannot select nested attribute on: title"
        );
        assert!(select(&[Json::Str(b"author.name")], &schema(), SelectRules::default()).is_ok());
        let grouped = SelectRules { group_by: &[b"title"], aggregates: true };
        assert!(select(&[Json::Str(b"title")], &schema(), grouped).is_ok());
        assert_eq!(
            String::from_utf8(select(&[Json::Str(b"score")], &schema(), grouped).unwrap_err()).unwrap(),
            "Cannot select \"score\": an aggregation query can only select the attributes it groups by"
        );
    }

    #[test]
    fn datetimes() {
        assert!(datetime_value(b"2024-01-01T00:00:00.000+00:00"));
        assert!(datetime_value(b"2024-01-01 00:00:00"));
        assert!(!datetime_value(b""));
        assert!(!datetime_value(b"not a date"));
        assert!(!datetime_value(b"12024-01-01"));
        assert!(!datetime_value(b"10000-01-01"));
    }
}
