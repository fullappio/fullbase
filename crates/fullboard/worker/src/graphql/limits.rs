use std::collections::{BTreeMap, BTreeSet};

use async_graphql::{
    Name, Request, ServerError, Value, Variables,
    parser::types::{ExecutableDocument, Selection, SelectionSet},
};
use serde_json::Value as Json;

use super::schema::{Config, list_field};

const DEFAULT_PAGE: usize = 25;

pub(super) fn check(request: &mut Request, config: &Config) -> Option<ServerError> {
    if config.max_complexity.is_none() && config.max_depth.is_none() {
        return None;
    }
    let supplied = request.variables.clone();
    let document = request.parsed_query().ok()?;
    for (_, operation) in document.operations.iter() {
        let mut variables = supplied.clone();
        for definition in &operation.node.variable_definitions {
            if let Some(default) = &definition.node.default_value {
                variables.entry(definition.node.name.node.clone()).or_insert_with(|| default.node.clone());
            }
        }
        let evaluator = &mut Evaluator {
            variables: &variables,
            document,
            max_complexity: config.max_complexity.unwrap_or(usize::MAX - 1),
            fragments: BTreeMap::new(),
            visited: BTreeSet::new(),
        };
        let summary = match evaluator.evaluate(&operation.node.selection_set.node, true, 0) {
            Ok(summary) => summary,
            // Standard validation reports a named fragment cycle or a syntactically invalid AST.
            Err(()) => continue,
        };
        let depth = summary.depth.saturating_sub(1);
        if let Some(max) = config.max_depth
            && depth > max
        {
            return Some(ServerError::new(format!("Max query depth should be {max} but got {depth}."), None));
        }
        let cost = summary.cost;
        if let Some(max) = config.max_complexity
            && cost > max
        {
            return Some(ServerError::new(format!("Max query complexity should be {max} but got {cost}."), None));
        }
    }
    None
}

#[derive(Clone, Copy, Default)]
struct Summary {
    cost: usize,
    depth: usize,
}

struct Evaluator<'a> {
    variables: &'a Variables,
    document: &'a ExecutableDocument,
    max_complexity: usize,
    fragments: BTreeMap<(Name, bool), Summary>,
    visited: BTreeSet<Name>,
}

impl Evaluator<'_> {
    fn evaluate(&mut self, set: &SelectionSet, root: bool, recursion: u16) -> Result<Summary, ()> {
        if recursion >= 64 {
            return Ok(Summary { cost: usize::MAX, depth: 65 });
        }
        let mut summary = Summary::default();
        for selection in &set.items {
            let entry = match &selection.node {
                Selection::Field(field) => {
                    let field = &field.node;
                    let children = self.evaluate(&field.selection_set.node, false, recursion + 1)?;
                    let depth = if field.selection_set.node.items.is_empty() { 0 } else { children.depth + 1 };
                    let excluded = field.name.node == "__schema"
                        || field.directives.iter().any(|directive| {
                            let name = directive.node.name.node.as_str();
                            directive
                                .node
                                .get_argument("if")
                                .and_then(|arg| {
                                    arg.node
                                        .clone()
                                        .into_const_with::<()>(|key| self.variables.get(&key).cloned().ok_or(()))
                                        .ok()
                                })
                                .is_some_and(|value| {
                                    (name == "skip" && value == Value::Boolean(true))
                                        || (name == "include" && value == Value::Boolean(false))
                                })
                        });
                    let cost = if excluded {
                        0
                    } else if root && list_field(field.name.node.as_str()) {
                        let queries = field.get_argument("queries").and_then(|argument| {
                            argument
                                .node
                                .clone()
                                .into_const_with::<()>(|name| self.variables.get(&name).cloned().ok_or(()))
                                .ok()
                        });
                        let overflow = self.max_complexity + 1;
                        let page = match queries.as_ref() {
                            Some(Value::String(query)) => page_size(std::iter::once(query.as_str()), overflow),
                            Some(Value::List(queries)) => page_size(
                                queries.iter().filter_map(|query| match query {
                                    Value::String(query) => Some(query.as_str()),
                                    _ => None,
                                }),
                                overflow,
                            ),
                            _ => DEFAULT_PAGE,
                        };
                        children.cost.max(1).saturating_mul(page).min(overflow)
                    } else {
                        children.cost.saturating_add(1)
                    };
                    Summary { cost, depth }
                }
                Selection::InlineFragment(fragment) => {
                    self.evaluate(&fragment.node.selection_set.node, root, recursion + 1)?
                }
                Selection::FragmentSpread(spread) => {
                    let name = &spread.node.fragment_name.node;
                    let key = (name.clone(), root);
                    if let Some(summary) = self.fragments.get(&key) {
                        *summary
                    } else {
                        let fragment = self.document.fragments.get(name).ok_or(())?;
                        if !self.visited.insert(name.clone()) {
                            return Err(());
                        }
                        let summary = self.evaluate(&fragment.node.selection_set.node, root, recursion + 1)?;
                        self.visited.remove(name);
                        self.fragments.insert(key, summary);
                        summary
                    }
                }
            };
            summary.depth = summary.depth.max(entry.depth);
            summary.cost = summary.cost.saturating_add(entry.cost);
        }
        Ok(summary)
    }
}

fn page_size<'a>(queries: impl Iterator<Item = &'a str>, overflow: usize) -> usize {
    for query in queries {
        let Ok(query) = serde_json::from_str::<Json>(query) else { continue };
        if query["method"] == "limit" {
            return query["values"]
                .get(0)
                .and_then(Json::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0)
                .unwrap_or(overflow)
                .min(overflow);
        }
    }
    DEFAULT_PAGE
}
