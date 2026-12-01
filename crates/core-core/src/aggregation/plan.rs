use core_index::{analyzer::AnalyzerSet, document::IndexPolicy, types::XPathId};
use core_protocol::{command_reponse_definitions::{AggregateCommand, MeasureSpec}, errors::CorelamoError};
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;
use simd_json::OwnedValue;
use std::collections::HashMap as StdHashMap;

pub(super) type Filters = StdHashMap<String, FieldQuery>;


pub(crate) struct LinkUse { pub(crate) link: XPathId, pub(crate) target: XPathId, pub(crate) filters: Option<Filters> }


pub struct AggregatePlan {
    pub(crate) filters: Option<Filters>,
    pub(crate) links: Vec<LinkUse>,
    pub(crate) groups: Vec<(usize, String)>,               // (link, field on the linked doc)
    pub(crate) measures: Vec<(MeasureSpec, Option<XPathId>)>,
    pub(crate) group_by: Vec<String>,
    pub(crate) names: Vec<String>,
}

impl AggregatePlan {
    pub fn compile(cmd: &AggregateCommand, policy: &IndexPolicy, analyzers: &AnalyzerSet) -> Result<Self, CorelamoError> {
        let bad = |m: String| CorelamoError::InvalidData(m);
        let mut links: Vec<LinkUse> = Vec::new();
        let link_of = |links: &mut Vec<LinkUse>, path: &str| -> Option<(usize, String)> {
            let (f, rest) = policy.link_fields().into_iter().find_map(|f| {
                path.strip_prefix(f.full_path.as_str())?.strip_prefix('/').map(|r| (f, r.to_owned()))
            })?;
            let x = f.xpath(policy);
              let i = if let Some(i) = links.iter().position(|l| l.link == x) {
                i
            } else {
                let target = policy.link_target_of(f).map_or(x, |t| t.xpath(policy));
                links.push(LinkUse { link: x, target, filters: None });
                links.len() - 1
            };
            Some((i, rest))
        };

        let mut own = IndexMap::new();
        let mut linked: Vec<(usize, IndexMap<String, OwnedValue>)> = Vec::new();
        for (path, v) in cmd.filters.iter().flatten() {
            match link_of(&mut links, path) {
                Some((i, rest)) => match linked.iter_mut().find(|(j, _)| *j == i) {
                    Some((_, m)) => { m.insert(rest, v.clone()); }
                    None => linked.push((i, IndexMap::from([(rest, v.clone())]))),
                },
                None => { own.insert(path.clone(), v.clone()); }
            }
        }
        for (i, raw) in linked {
            let compiled = resolve_filters(&raw, analyzers, policy, true)?;
            if let Some(l) = links.get_mut(i) { l.filters = Some(compiled); }
        }
        let filters = if own.is_empty() { None } else { Some(resolve_filters(&own, analyzers, policy, true)?) };

        let mut groups = Vec::new();
        for path in &cmd.group_by {
            groups.push(link_of(&mut links, path)
                .ok_or_else(|| bad(format!("group_by '{path}' must be <link field>/<field>")))?);
        }
        let mut measures = Vec::new();
        for (name, spec) in &cmd.measures {
            let xpath = match spec {
                MeasureSpec::Count(f) if f == "*" => None,
                MeasureSpec::Count(f) | MeasureSpec::Sum(f) | MeasureSpec::Avg(f) => Some(
                    policy.field_by_path(f).filter(|p| p.kind.is_numeric() || p.kind.is_date())
                        .ok_or_else(|| bad(format!("measure '{name}': '{f}' is not a number field")))?
                        .xpath(policy)),
            };
            measures.push((spec.clone(), xpath));
        }
        Ok(Self { filters, links, groups, measures, group_by: cmd.group_by.clone(),
                  names: cmd.measures.keys().cloned().collect() })
    }
}
