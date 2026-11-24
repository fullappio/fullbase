use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{EFFECTIVE_ENTRY, NOW, query::Expansion};
use crate::records::numbers::{DECIMAL_RADIX, decimal_parts};

pub(super) fn resolve(db: &D1Database, request: &Expansion<'_>, index: u32) -> Result<D1PreparedStatement> {
    let gate = request.selection;
    let radix = DECIMAL_RADIX;
    let [min_high, min_low] = decimal_parts(i128::from(i64::MIN));
    let [max_high, max_low] = decimal_parts(i128::from(i64::MAX));
    db.prepare(format!(r#"
        WITH marker AS MATERIALIZED (
            SELECT o.*,s.definition AS number_spec FROM platform_transaction_operations o
            JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
            JOIN platform_transaction_numeric_specs s
              ON (s.project_id,s.transaction_id,s.position)=(o.project_id,o.transaction_id,o.position)
            JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
            WHERE {gate} AND t.id=?3 AND t.status='pending' AND t.operations=?6 AND t.expires_at_ms>={NOW}
              AND coalesce(o.operation_index,o.position)=?5 AND o.resolution=0
              AND (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)=o.schema_revision
        ), earlier AS MATERIALIZED (
            SELECT o.* FROM platform_transaction_operations o JOIN marker m
              ON (o.project_id,o.transaction_id,o.database_id,o.collection_id,o.record_id)=
                 (m.project_id,m.transaction_id,m.database_id,m.collection_id,m.record_id)
            WHERE coalesce(o.operation_index,o.position)<?5 AND o.action IN ('create','update','delete')
              AND {EFFECTIVE_ENTRY} AND json_type(o.numeric_error,'$.MissingRecord') IS NULL
            ORDER BY coalesce(o.operation_index,o.position) DESC,o.position DESC LIMIT 1
        ), input AS MATERIALIZED (
            SELECT m.*,p.action='delete' AS missing,p.payload AS original,
                json_extract(m.number_spec,'$.domain') AS domain,
                json_extract(m.number_spec,'$.field') AS field,
                json_extract(m.number_spec,'$.direction') AS direction,
                '$.' || json_quote(json_extract(m.number_spec,'$.field')) AS field_path,
                json_extract(m.number_spec,'$.step[0]') AS step_high,
                json_extract(m.number_spec,'$.step[1]') AS step_low,
                json_extract(m.number_spec,'$.delta') AS delta
            FROM marker m CROSS JOIN earlier p WHERE p.resolution=2
        ), value AS MATERIALIZED (
            SELECT i.*,json_type(i.original,i.field_path) AS kind,json_extract(i.original,i.field_path) AS prior_value,
                CASE json_type(i.original,i.field_path)
                    WHEN 'text' THEN json_extract(i.original,i.field_path)
                    WHEN 'integer' THEN i.original -> i.field_path
                    ELSE '0'
                END AS prior_text
            FROM input i
        ), digits AS MATERIALIZED (
            SELECT v.*,CASE WHEN substr(prior_text,1,1)='-' THEN -1 ELSE 1 END AS sign,
                CASE WHEN substr(prior_text,1,1) IN ('+','-') THEN substr(prior_text,2) ELSE prior_text END AS digits
            FROM value v
        ), magnitude AS MATERIALIZED (
            SELECT d.*,ltrim(digits,'0') AS magnitude FROM digits d
        ), operands AS MATERIALIZED (
            SELECT m.*,
                -- Parse signed numbers and imported integer strings without SQLite's saturating cast.
                (kind IS NULL OR (kind='null' AND domain='integer') OR
                    ((kind='integer' OR (kind='text' AND domain='integer'))
                        AND digits<>'' AND digits NOT GLOB '*[^0-9]*'
                        AND (length(magnitude)<19 OR (sign=-1 AND length(magnitude)=19 AND magnitude<='9223372036854775808')
                          OR (sign=1 AND kind='text' AND length(magnitude)=19 AND magnitude<='9223372036854775807')
                          OR (sign=1 AND kind='integer' AND (length(magnitude)<20 OR
                              (length(magnitude)=20 AND magnitude<='18446744073709551615')))))) AS exact_input,
                sign*CAST(substr(magnitude,1,max(length(magnitude)-9,0)) AS INTEGER)+step_high AS high,
                sign*CAST(substr(magnitude,-9) AS INTEGER)+step_low AS low,
                CAST(coalesce(prior_value,0) AS REAL)+delta AS approximate
            FROM magnitude m
        ), sum AS MATERIALIZED (
            SELECT o.*,(low % {radix} + {radix}) % {radix} AS low_part FROM operands o
        ), normalized AS MATERIALIZED (
            SELECT s.*,high+(low-low_part)/{radix} AS high_part FROM sum s
        ), computed AS MATERIALIZED (
            SELECT n.*,
                CASE WHEN exact_input AND (high_part,low_part) BETWEEN ({min_high},{min_low}) AND ({max_high},{max_low})
                    THEN CASE WHEN high_part<0 THEN (high_part+1)*{radix}+(low_part-{radix})
                              ELSE high_part*{radix}+low_part END
                END AS exact_value
            FROM normalized n
        ), outcome AS MATERIALIZED (
            SELECT n.*,
                CASE
                    WHEN missing THEN json_object('MissingRecord',record_id)
                    WHEN domain='invalid' THEN number_spec -> '$.error'
                    WHEN domain='integer' AND (step_high,step_low)=(0,0) THEN NULL
                    WHEN domain='integer' AND NOT exact_input THEN json_object('NonNumeric',field)
                    WHEN domain IN ('dynamic','float') AND
                        coalesce(kind NOT IN ('integer','real') AND NOT (domain='float' AND kind='null'),0)
                        THEN json_object('NonNumeric',field)
                    WHEN domain='dynamic' AND exact_value IS NULL AND abs(approximate)>1.7976931348623157e308
                        THEN json_object('NonNumeric',field)
                    WHEN domain='integer' AND (high_part,low_part) >
                        (json_extract(number_spec,'$.upper.value[0]'),json_extract(number_spec,'$.upper.value[1]'))
                      OR domain='float' AND approximate>json_extract(number_spec,'$.upper.value')
                        THEN json_object('Limit',json_object('field',field,'direction','Increment','bound',
                            json_extract(number_spec,'$.upper.label')))
                    WHEN domain='integer' AND (high_part,low_part) <
                        (json_extract(number_spec,'$.lower.value[0]'),json_extract(number_spec,'$.lower.value[1]'))
                      OR domain='float' AND approximate<json_extract(number_spec,'$.lower.value')
                        THEN json_object('Limit',json_object('field',field,'direction','Decrement','bound',
                            json_extract(number_spec,'$.lower.label')))
                    WHEN domain='dynamic' AND json_type(number_spec,'$.bound')='object' AND CASE
                        WHEN exact_value IS NOT NULL AND json_type(number_spec,'$.exact_bound')='array' THEN
                            CASE WHEN direction='Increment' THEN (high_part,low_part) >
                                (json_extract(number_spec,'$.exact_bound[0]'),json_extract(number_spec,'$.exact_bound[1]'))
                            ELSE (high_part,low_part) <
                                (json_extract(number_spec,'$.exact_bound[0]'),json_extract(number_spec,'$.exact_bound[1]')) END
                        WHEN direction='Increment' THEN cast(coalesce(exact_value,approximate) AS REAL)>json_extract(number_spec,'$.bound.value')
                        ELSE cast(coalesce(exact_value,approximate) AS REAL)<json_extract(number_spec,'$.bound.value')
                    END THEN json_object('Limit',json_object('field',field,'direction',direction,'bound',
                        json_extract(number_spec,'$.bound.label')))
                END AS failure,
                coalesce(domain='integer' AND (step_high,step_low)=(0,0),0) AS unchanged
            FROM computed n
        ), tail AS MATERIALIZED (
            SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?3
        )
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,
           schema_revision,action,payload,resolution,replaces_position,numeric_error,skip_write)
        SELECT m.project_id,m.transaction_id,tail.position+1,?5,?4,m.database_id,m.collection_id,m.record_id,m.database_type,
            m.schema_revision,'update',
            CASE WHEN m.failure IS NOT NULL OR m.unchanged THEN m.original
                 WHEN m.exact_value IS NOT NULL THEN json_set(m.original,m.field_path,m.exact_value)
                 -- Keep enough digits to round-trip a binary64 value and preserve its numeric kind.
                 ELSE json_set(m.original,m.field_path,json(printf('%!.17g',m.approximate))) END,
            2,m.position,m.failure,m.unchanged
        FROM outcome m CROSS JOIN tail
    "#)).bind_refs(request.args.into_iter().chain([request.token]).map(D1Type::Text).collect::<Vec<_>>().iter().chain([
        &D1Type::Integer(index as i32),&D1Type::Integer(request.count as i32),
    ]))
}
