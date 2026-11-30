use indexmap::IndexMap;
use serde::Deserialize;
use simd_json::OwnedValue;
use simd_json::owned::Object;
use crate::command_reponse_definitions::{Command, ResponseData};
use crate::errors::CorelamoError;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregateCommand {
    pub filters: Option<IndexMap<String, OwnedValue>>,
    #[serde(default)]
    pub group_by: Vec<String>,
    pub measures: IndexMap<String, MeasureSpec>,
}
impl Command for AggregateCommand {}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeasureSpec { Count(String), Sum(String), Avg(String) }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasureValue { Count(u64), Number(f64), Empty }

pub struct AggregateResponse {
    pub group_by: Vec<String>,
    pub measures: Vec<String>,
    pub groups: Vec<(Vec<Option<String>>, Vec<MeasureValue>)>,
    pub total: Vec<MeasureValue>,
}

impl AggregateResponse {
    fn values(&self, values: &[MeasureValue]) -> OwnedValue {
        let mut o = Object::new();
        for (name, v) in self.measures.iter().zip(values) {
            o.insert(name.clone(), match v {
                MeasureValue::Count(c) => OwnedValue::from(*c),
                MeasureValue::Number(n) => OwnedValue::from(*n),
                MeasureValue::Empty => OwnedValue::from(()),
            });
        }
        OwnedValue::from(o)
    }
}

impl ResponseData for AggregateResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let groups: Vec<OwnedValue> = self.groups.iter().map(|(key, values)| {
            let mut k = Object::new();
            for (path, label) in self.group_by.iter().zip(key) {
                k.insert(path.clone(), label.clone().map_or(OwnedValue::from(()), OwnedValue::from));
            }
            let mut g = Object::new();
            g.insert("key".into(), OwnedValue::from(k));
            g.insert("values".into(), self.values(values));
            OwnedValue::from(g)
        }).collect();
        let mut out = Object::new();
        out.insert("groups".into(), OwnedValue::from(groups));
        out.insert("total".into(), self.values(&self.total));
        Ok(OwnedValue::from(out))
    }
}