use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    analyzer::{
        Analyzer,
        analyzer_config::{AnalyzerConfig, CharFilter},
        text_analyzer::AnalyzerSet,
    },
    datetimes::validate_date_format,
    hash::stable_hash64,
    numeric_values::{parse_float, parse_integer},
    types::XPathId,
    write_atomically,
};
use ahash::{HashMap, HashMapExt, HashSet};
use core_timing::timed;
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Normalization used by the exact index and exact queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactMode {
    CaseSensitive,
    CaseInsensitive,
}

impl ExactMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CaseSensitive => "case-sensitive",
            Self::CaseInsensitive => "case-insensitive",
        }
    }

    pub const fn lowercases(self) -> bool {
        matches!(self, Self::CaseInsensitive)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "case-sensitive" => Some(Self::CaseSensitive),
            "case-insensitive" => Some(Self::CaseInsensitive),
            _ => None,
        }
    }
    /// Key used to match a link value to its target value. None = blank.
    pub fn link_key(self, raw: &str) -> Option<i64> {
        let words: Vec<String> = raw
            .split_whitespace()
            .map(|w| {
                if self.lowercases() {
                    w.to_lowercase()
                } else {
                    w.to_owned()
                }
            })
            .collect();
        if words.is_empty() {
            return None;
        }
        i64::try_from(stable_hash64(words.join(" ").as_bytes()) >> 1).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeightInterval {
    pub min: u16,
    pub max: u16,
}

impl WeightInterval {
    pub const TITLE: Self = Self { min: 65, max: 90 };
    pub const TEXT: Self = Self { min: 1, max: 75 };
    pub const DEFAULT: Self = Self { min: 1, max: 100 };

    #[must_use]
    pub fn new(min: u16, max: u16) -> Option<Self> {
        (min <= max).then_some(Self { min, max })
    }
}

//TODO: make configurable?
pub const ARRAY_GAP: u32 = 10;

//for each field
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldPolicy {
    pub name: String,
    pub kind: FieldKind,
    pub searchable: bool,
    pub list: bool,
    pub weight: WeightInterval,
    pub exact: Option<ExactMode>,
    pub repeated: bool, // array of strings nums/bools
    pub subfields: Vec<Self>,
    pub full_path: String,
    pub analyzer: Option<String>,
    pub row_keyed: bool,
    pub depth: u32,
    pub vector: bool,
    pub date_format: Option<String>,
    pub link: Option<String>,
    /// set by resolve(): exact mode used for link keys (on $link fields and on their targets)
    pub link_key: Option<ExactMode>,
}

impl Serialize for FieldPolicy {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.repeated {
            use serde::ser::SerializeSeq;
            let mut seq = s.serialize_seq(Some(1))?;
            seq.serialize_element(
                &(Self {
                    repeated: false,
                    ..self.clone()
                }),
            )?;
            seq.end()
        } else {
            use serde::ser::SerializeMap;
            let defaults = self.kind.defaults();
            let mut m = s.serialize_map(None)?;

            if self.kind != FieldKind::Struct {
                m.serialize_entry("$type", &self.kind)?;
            }
            if self.searchable != defaults.searchable {
                m.serialize_entry("$searchable", &self.searchable)?;
            }

            if let Some(a) = &self.analyzer {
                m.serialize_entry("$analyzer", a)?;
            }

            if self.list != defaults.list {
                m.serialize_entry("$list", &self.list)?;
            }
            if self.weight != defaults.weight {
                m.serialize_entry("$weight", &self.weight)?;
            }

            if matches!(
                self.kind,
                FieldKind::Text | FieldKind::Id | FieldKind::IdAuto
            ) && self.exact != defaults.exact
                && let Some(mode) = self.exact
            {
                m.serialize_entry("$exact", mode.as_str())?;
            }

            if self.repeated {
                m.serialize_entry("$repeated", &self.repeated)?;
            }
            if self.vector {
                m.serialize_entry("$vector", &self.vector)?;
            }

            if let Some(fmt) = &self.date_format {
                m.serialize_entry("$format", fmt)?;
            }
             if let Some(target) = &self.link {
                m.serialize_entry("$link", target)?;
            }

            for sub in &self.subfields {
                m.serialize_entry(&sub.name, sub)?;
            }
            m.end()
        }
    }
}

impl FieldPolicy {
    pub fn new(name: impl Into<String>, kind: FieldKind) -> Self {
        let name = name.into();
        Self::leaf(&name, kind)
    }

    fn leaf(name: &str, kind: FieldKind) -> Self {
        let defaults = kind.defaults();
        Self {
            name: name.to_owned(),
            kind,
            searchable: defaults.searchable,
            list: defaults.list,
            weight: defaults.weight,
            analyzer: None,
            exact: defaults.exact,
            repeated: false,
            subfields: Vec::new(),
            full_path: name.to_owned(),
            row_keyed: false,
            depth: 0,
            vector: false,
            date_format: defaults.date_format.map(str::to_owned),
            link:None,
            link_key:None
        }
    }

    fn struct_with(name: &str, subfields: Vec<Self>) -> Self {
        let defaults = FieldKind::Struct.defaults();
        Self {
            name: name.to_owned(),
            kind: FieldKind::Struct,
            searchable: defaults.searchable,
            list: defaults.list,
            weight: defaults.weight,
            analyzer: None,
            exact: defaults.exact,
            repeated: false,
            subfields,
            full_path: name.to_owned(),
            row_keyed: false,
            depth: 0,
            vector: false,
            date_format: None,
            link:None,
            link_key:None
        }
    }

    fn from_json(name: &str, value: &Value) -> Result<Self, String> {
        if name.is_empty() {
            return Err("field name must not be empty".to_owned());
        }
        if name.contains('/') {
            return Err(format!("field name '{name}' must not contain '/'"));
        }
        match value {
            Value::String(s) => {
                let kind = kind_from_str(s)
                    .ok_or_else(|| format!("field '{name}': unknown type '{s}'"))?;
                Ok(Self::leaf(name, kind))
            }

            Value::Object(obj) => match obj.get("$type").and_then(Value::as_str) {
                Some("struct") | None => Self::struct_from_obj(name, obj),
                Some(t) => Self::leaf_from_obj(name, t, obj),
            },

            Value::Array(items) => {
                if items.len() != 1 {
                    return Err(format!(
                        "repeated field '{name}' needs exactly one element, got {}",
                        items.len()
                    ));
                }
                let first = items
                    .first()
                    .ok_or_else(|| format!("field {name} has no items"))?;
                let mut f = Self::from_json(name, first)?;
                f.repeated = true;
                Ok(f)
            }

            other => Err(format!(
                "field '{name}': expected a string, object or array, got {}",
                json_kind_name(other)
            )),
        }
    }

    fn leaf_from_obj(
        name: &str,
        type_str: &str,
        obj: &serde_json::Map<String, Value>,
    ) -> Result<Self, String> {
        //for something like $is_big: true reject
         reject_unknown_setting(
            obj,
            &[
                "$type",
                "$exact",
                "$searchable",
                "$list",
                "$analyzer",
                "$weight",
                "$vector",
                "$format",
                "$link",
            ],
            name,
        )?;

        let kind = kind_from_str(type_str)
            .ok_or_else(|| format!("field '{name}': unknown type '{type_str}'"))?;
        let mut f = Self::leaf(name, kind);

        if kind == FieldKind::Bool && obj.contains_key("$searchable") {
            return Err(format!("field '{name}': bool fields cannot be searchable"));
        }
        if kind == FieldKind::Bool && obj.contains_key("$exact") {
            return Err(format!(
                "field '{name}': bool fields cannot have an exact index"
            ));
        }

        if let Some(e) = obj.get("$exact") {
            if !matches!(kind, FieldKind::Text | FieldKind::Id | FieldKind::IdAuto) {
                return Err(format!(
                    "field '{name}': $exact is not configurable for {} fields",
                    kind.label()
                ));
            }
            let raw = e.as_str().ok_or_else(|| {
                format!("field '{name}': $exact must be \"case-sensitive\" or \"case-insensitive\"")
            })?;
            let mode = ExactMode::parse(raw).ok_or_else(|| {
                format!("field '{name}': $exact must be \"case-sensitive\" or \"case-insensitive\"")
            })?;
            f.exact = Some(mode);
        }

        if let Some(b) = obj.get("$searchable") {
            f.searchable = b
                .as_bool()
                .ok_or_else(|| format!("field '{name}': $searchable must be a bool"))?;
        }
        if let Some(b) = obj.get("$list") {
            f.list = b
                .as_bool()
                .ok_or_else(|| format!("field '{name}': $list must be a bool"))?;
        }

        if let Some(a) = obj.get("$analyzer") {
            f.analyzer = Some(
                a.as_str()
                    .ok_or_else(|| format!("field '{name}': $analyzer must be a string"))?
                    .to_owned(),
            );
        }

        if let Some(w) = obj.get("$weight") {
            f.weight = parse_weight(w).map_err(|e| format!("field '{name}': $weight: {e}"))?;
        }
        if let Some(v) = obj.get("$vector") {
            f.vector = v
                .as_bool()
                .ok_or_else(|| format!("field '{name}': $vector must be a bool"))?;
        }

        if let Some(fmt) = obj.get("$format") {
            let fmt = fmt
                .as_str()
                .ok_or_else(|| format!("field '{name}': $format must be a string"))?
                .to_owned();
            if kind != FieldKind::DateTime {
                return Err(format!(
                    "field '{name}': $format is only valid on a date field (got {})",
                    kind.label()
                ));
            }
            validate_date_format(&fmt)
                .map_err(|e| format!("field '{name}': invalid $format: {e}"))?;
            f.date_format = Some(fmt);
        } else if kind == FieldKind::DateTime {
            f.date_format = Some("YYYY-MM-DD".into());
        }
        if let Some(target) = obj.get("$link") {
            if !matches!(kind, FieldKind::Text | FieldKind::Id) {
                return Err(format!("field '{name}': $link is only valid on text or id fields"));
            }
            let target = target.as_str().filter(|t| !t.is_empty()).ok_or_else(|| {
                format!("field '{name}': $link must be the name of a field in this policy")
            })?;
            f.link = Some(target.to_owned());
        }

        Ok(f)
    }

    fn struct_from_obj(name: &str, obj: &serde_json::Map<String, Value>) -> Result<Self, String> {
        reject_unknown_setting(obj, &["$type", "$weight", "$searchable", "$list"], name)?;

        let mut subfields = Vec::new();
        for (k, val) in obj {
            if k.starts_with('$') {
                continue;
            }
            subfields.push(Self::from_json(k, val)?);
        }
        let mut f = Self::struct_with(name, subfields);
        if let Some(w) = obj.get("$weight") {
            f.weight = parse_weight(w).map_err(|e| format!("field '{name}': $weight: {e}"))?;
        }
        if let Some(b) = obj.get("$searchable") {
            f.searchable = b
                .as_bool()
                .ok_or_else(|| format!("field '{name}': $searchable must be a bool"))?;
        }
        Ok(f)
    }

    #[allow(
        clippy::panic,
        reason = "invariant: IndexPolicy::resolve() registers every field's xpath; a miss is a bug"
    )]
    #[must_use]
    pub fn xpath(&self, policy: &IndexPolicy) -> XPathId {
        policy
            .xpath_of(&self.full_path)
            .unwrap_or_else(|| panic!("field '{}' has no registered xpath", self.full_path))
    }

    #[must_use]
    pub const fn searchable(&self) -> bool {
        self.searchable
    }

    #[must_use]
    pub const fn has_exact_index(&self) -> bool {
        match self.kind {
            FieldKind::Text => self.exact.is_some(),
            FieldKind::Id | FieldKind::IdAuto => self.searchable && self.exact.is_some(),
            FieldKind::Integer | FieldKind::Float | FieldKind::DateTime => self.searchable,
            FieldKind::Bool | FieldKind::Struct | FieldKind::None => false,
        }
    }

    #[must_use]
    pub fn exact_xpath(&self, policy: &IndexPolicy) -> Option<XPathId> {
        if !self.has_exact_index() {
            return None;
        }
        policy.exact_xpath_of(&self.full_path)
    }

    // Yields the field itself if it's an indexed leaf, else recurses into Array subfields.
    pub fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a Self>) {
        if self.kind == FieldKind::Struct {
            for sub in &self.subfields {
                sub.collect_leaves(out);
            }
        } else if self.kind != FieldKind::None {
            out.push(self);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPolicy {
    pub analyzers: IndexMap<String, AnalyzerConfig>,
    pub fields: Vec<FieldPolicy>,
    registry: FieldRegistry,
}

impl Serialize for IndexPolicy {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        if !self.analyzers.is_empty() {
            m.serialize_entry("analyzers", &self.analyzers)?;
        }
        let document: IndexMap<&str, &FieldPolicy> =
            self.fields.iter().map(|f| (f.name.as_str(), f)).collect();
        m.serialize_entry("document", &document)?;
        m.end()
    }
}

impl<'de> Deserialize<'de> for IndexPolicy {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let obj = value
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("policy must be a JSON object"))?;

        let analyzers: IndexMap<String, AnalyzerConfig> = match obj.get("analyzers") {
            Some(v) => serde_json::from_value(v.clone()).map_err(serde::de::Error::custom)?,
            None => IndexMap::new(),
        };

        let doc_obj = obj
            .get("document")
            .and_then(Value::as_object)
            .ok_or_else(|| serde::de::Error::custom("policy must have a 'document' object"))?;

        let mut fields = Vec::with_capacity(doc_obj.len());
        for (name, v) in doc_obj {
            fields.push(FieldPolicy::from_json(name, v).map_err(serde::de::Error::custom)?);
        }
        Ok(Self {
            analyzers,
            fields,
            registry: FieldRegistry::new(),
        })
    }
}

impl IndexPolicy {
    pub const POLICY_FILE_NAME: &'static str = "policy.json";
    pub const FULL_FILE_NAME: &'static str = "policy.json.full";
    pub const REGISTRY_FILE_NAME: &'static str = "xpath_registry.json";

    fn policy_path(root: &Path) -> PathBuf {
        root.join(Self::POLICY_FILE_NAME)
    }

    fn full_path(root: &Path) -> PathBuf {
        root.join(Self::FULL_FILE_NAME)
    }

    fn registry_path(root: &Path) -> PathBuf {
        root.join(Self::REGISTRY_FILE_NAME)
    }
    pub fn link_fields(&self) -> Vec<&FieldPolicy> {
        self.indexed_fields().into_iter().filter(|f| f.link.is_some()).collect()
    }
    pub fn link_targets(&self) -> Vec<&FieldPolicy> {
        self.fields.iter().filter(|f| f.link.is_none() && f.link_key.is_some()).collect()
    }
    pub fn link_target_of(&self, f: &FieldPolicy) -> Option<&FieldPolicy> {
        let name = f.link.as_ref()?;
        self.fields.iter().find(|x| &x.name == name)
    }
    #[must_use]
    pub const fn new(
        analyzers: IndexMap<String, AnalyzerConfig>,
        fields: Vec<FieldPolicy>,
    ) -> Self {
        Self {
            fields,
            analyzers,
            registry: FieldRegistry::new(),
        }
    }

    pub fn from_json(contents: &str) -> io::Result<Self> {
        serde_json::from_str(contents).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    #[must_use]
    pub fn leaf_by_path(&self, path: &str) -> Option<&FieldPolicy> {
        fn find<'a>(fields: &'a [FieldPolicy], path: &str) -> Option<&'a FieldPolicy> {
            for f in fields {
                if f.kind == FieldKind::Struct {
                    if let Some(hit) = find(&f.subfields, path) {
                        return Some(hit);
                    }
                } else if f.full_path == path {
                    return Some(f);
                }
            }
            None
        }
        find(&self.fields, path)
    }

    // validates if everything is fine for policy
    pub fn validate(&self) -> io::Result<()> {
        let mut names = HashSet::default();

        for field in &self.fields {
            if !names.insert(field.name.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("duplicate field name '{}'", field.name),
                ));
            }
        }

        let id_count = self
            .fields
            .iter()
            .filter(|f| matches!(f.kind, FieldKind::Id | FieldKind::IdAuto))
            .count();
        if id_count != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("policy must have exactly one id field, found {id_count}"),
            ));
        }

        for field in &self.fields {
            validate_field(field, 0)?;
        }

        for field in self.indexed_fields() {
            if let Some(name) = &field.analyzer
                && !self.analyzers.contains_key(name)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "field '{}' references unknown analyzer '{name}'",
                        field.name
                    ),
                ));
            }
        }

        for (name, cfg) in &self.analyzers {
            if let (Some(min), Some(max)) = (cfg.min_length, cfg.max_length)
                && min > max
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("analyzer '{name}': min_length {min} > max_length {max}"),
                ));
            }
        }

        for (name, cfg) in &self.analyzers {
            if let (Some(min), Some(max)) = (cfg.min_length, cfg.max_length)
                && min > max
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("analyzer '{name}': min_length {min} > max_length {max}"),
                ));
            }

            for filter in &cfg.char_filters {
                if let CharFilter::PatternReplace { pattern_replace } = filter {
                    regex::Regex::new(&pattern_replace.pattern).map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "analyzer '{name}': invalid pattern_replace pattern '{}': {e}",
                                pattern_replace.pattern
                            ),
                        )
                    })?;
                }
            }
        }
        for f in self.indexed_fields() {
            let Some(name) = &f.link else { continue };
            let invalid = |m: String| io::Error::new(io::ErrorKind::InvalidData, m);
            if f.repeated {
                return Err(invalid(format!(
                    "field '{}': $link needs an array of objects, not a flat list",
                    f.full_path
                )));
            }
            let t = self
                .fields
                .iter()
                .find(|x| &x.name == name)
                .ok_or_else(|| {
                    invalid(format!(
                        "field '{}': $link target '{name}' is not a top-level field",
                        f.full_path
                    ))
                })?;
            if t.full_path == f.full_path
                || !matches!(t.kind, FieldKind::Text | FieldKind::Id)
                || t.repeated
                || t.exact.is_none()
                || t.link.is_some()
            {
                return Err(invalid(format!(
                    "field '{}': $link target '{name}' must be a single text/id field with $exact",
                    f.full_path
                )));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn field_analyzers(&self, analyzers: &AnalyzerSet) -> HashMap<XPathId, Analyzer> {
        let mut map = HashMap::new();
        for field in self.searchable_fields() {
            let analyzer = field
                .analyzer
                .as_deref()
                .and_then(|name| analyzers.get(name))
                .unwrap_or_else(|| analyzers.default_analyzer())
                .clone();
            map.insert(field.xpath(self), analyzer);
        }
        map
    }

    #[must_use]
    pub fn default_document() -> Self {
        let mut analyzers = IndexMap::new();
        analyzers.insert("$default".to_owned(), AnalyzerConfig::builtin_default());

        Self::new(
            analyzers,
            vec![
                FieldPolicy::new("id", FieldKind::IdAuto),
                FieldPolicy {
                    weight: WeightInterval::TITLE,
                    ..FieldPolicy::new("title", FieldKind::Text)
                },
                FieldPolicy::new("body", FieldKind::Text),
                FieldPolicy {
                    searchable: true,
                    ..FieldPolicy::new("year", FieldKind::Integer)
                },
            ],
        )
    }
    #[must_use]
    pub fn id_field(&self) -> Option<&FieldPolicy> {
        self.fields
            .iter()
            .find(|f| matches!(f.kind, FieldKind::Id | FieldKind::IdAuto))
    }

    pub fn analyzer_for(&self, field: &FieldPolicy) -> AnalyzerConfig {
        if let Some(name) = &field.analyzer
            && let Some(cfg) = self.analyzers.get(name)
        {
            return cfg.clone();
        }

        //either user defined $default or the hardcoded
        self.analyzers
            .get("$default")
            .cloned()
            .unwrap_or_else(AnalyzerConfig::builtin_default)
    }

    #[must_use]
    pub fn indexed_fields(&self) -> Vec<&FieldPolicy> {
        let mut out = Vec::new();
        for f in &self.fields {
            f.collect_leaves(&mut out);
        }
        out
    }

    #[must_use]
    pub fn has_hidden_fields(&self) -> bool {
        self.indexed_fields().into_iter().any(|f| !f.list)
    }

    #[must_use]
    pub fn xpath_of(&self, name: &str) -> Option<XPathId> {
        self.registry.get(name)
    }

    #[must_use]
    pub fn exact_xpath_of(&self, name: &str) -> Option<XPathId> {
        self.registry.get_exact(name)
    }

    #[must_use]
    pub fn searchable_fields(&self) -> Vec<&FieldPolicy> {
        self.indexed_fields()
            .into_iter()
            .filter(|field| field.searchable())
            .collect()
    }

    #[must_use]
    pub fn searchable_xpaths(&self) -> Vec<XPathId> {
        self.searchable_fields()
            .into_iter()
            .map(|field| field.xpath(self))
            .collect()
    }
    #[must_use]
    pub fn vector_fields(&self) -> Vec<&FieldPolicy> {
        self.indexed_fields()
            .into_iter()
            .filter(|field| field.vector)
            .collect()
    }

    #[must_use]
    pub fn vector_xpaths(&self) -> Vec<XPathId> {
        self.vector_fields()
            .into_iter()
            .map(|field| field.xpath(self))
            .collect()
    }

    pub fn resolve(&mut self, root: impl AsRef<Path>) -> io::Result<()> {
        let root = root.as_ref();
        let registry_path = Self::registry_path(root);
        let mut registry = FieldRegistry::load(&registry_path)?;

        let before = registry.len();
        for field in &mut self.fields {
            stamp_field(field, "", 0, &mut registry);
        }
        stamp_link_keys(&mut self.fields);
        if registry.len() != before {
            registry.save(&registry_path)?;
        }

        self.registry = registry;
        Ok(())
    }

    fn write_full(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let full = serde_json::to_string_pretty(&Full(self))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomically(&Self::full_path(root.as_ref()), full.as_bytes())
    }

    #[timed(database_lifecycle)]
    pub fn load(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref();
        let contents = fs::read_to_string(Self::policy_path(root))?;
        let mut policy: Self = serde_json::from_str(&contents)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        policy.validate()?;
        policy.resolve(root)?;
        policy.write_full(root)?; // keep policy.json.full in sync
        Ok(policy)
    }

    #[must_use]
    pub fn field_by_path(&self, path: &str) -> Option<&FieldPolicy> {
        fn find<'a>(fields: &'a [FieldPolicy], path: &str) -> Option<&'a FieldPolicy> {
            for f in fields {
                if f.full_path == path {
                    return Some(f);
                }
                if f.kind == FieldKind::Struct
                    && let Some(hit) = find(&f.subfields, path)
                {
                    return Some(hit);
                }
            }
            None
        }
        find(&self.fields, path)
    }

    #[timed(writing_files)]
    pub fn save(&mut self, root: impl AsRef<Path>) -> io::Result<()> {
        let root = root.as_ref();
        self.validate()?;
        self.resolve(root)?;

        // full resolved (defaults + stamps) first: the loader reads policy.json, so it must be
        // the last file to change
        let full = serde_json::to_string_pretty(&Full(self))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomically(&Self::full_path(root), full.as_bytes())?;

        // minimal (hide defaults) -> policy.json
        let minimal = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomically(&Self::policy_path(root), minimal.as_bytes())
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum FieldKind {
    None,
    Text,
    Integer,
    Float,
    DateTime,
    Id,
    IdAuto,
    Struct, // list of objects
    Bool,
}

impl Serialize for FieldKind {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.label())
    }
}

impl<'de> Deserialize<'de> for FieldKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        kind_from_str(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown field type '{s}'")))
    }
}

#[derive(Debug, Clone, Copy)]
struct FieldDefaults {
    searchable: bool,
    list: bool,
    weight: WeightInterval,
    exact: Option<ExactMode>,
    date_format: Option<&'static str>,
}

// reasonable default for each type of field based on my intuition
impl FieldKind {
    const fn defaults(self) -> FieldDefaults {
        match self {
            Self::Text => FieldDefaults {
                searchable: true,
                list: true,
                weight: WeightInterval::TEXT,
                exact: None,
                date_format: None,
            },
            Self::Id => FieldDefaults {
                searchable: true,
                list: true,
                weight: WeightInterval::DEFAULT,
                exact: Some(ExactMode::CaseSensitive),
                date_format: None,
            },
            Self::IdAuto | Self::Integer | Self::Float | Self::Bool | Self::Struct | Self::None => FieldDefaults {
                searchable: false,
                list: true,
                weight: WeightInterval::DEFAULT,
                exact: None,
                date_format: None,
            },
            Self::DateTime => FieldDefaults {
                searchable: false,
                list: true,
                weight: WeightInterval::DEFAULT,
                exact: None,
                date_format: Some("YYYY-MM-DD"),
            },
            }
    }

    #[must_use]
    pub const fn is_numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Float)
    }

    #[must_use]
    pub const fn is_bool(self) -> bool {
        matches!(self, Self::Bool)
    }

    #[must_use]
    pub const fn is_date(self) -> bool {
        matches!(self, Self::DateTime)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Text => "text",
            Self::Integer => "int",
            Self::Float => "float",
            Self::DateTime => "date",
            Self::Id => "id",
            Self::IdAuto => "id_auto",
            Self::Struct => "struct",
            Self::Bool => "bool",
        }
    }

    pub fn validate_value(self, raw: &str) -> Result<(), String> {
        let valid = match self {
            Self::Integer => parse_integer(raw).is_ok(),
            Self::Float => parse_float(raw).is_ok(),
            Self::Bool => matches!(raw.trim(), "true" | "false"),
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Err(format!("expected {}, got '{}'", self.label(), raw.trim()))
        }
    }
}

fn kind_from_str(s: &str) -> Option<FieldKind> {
    match s {
        "none" => Some(FieldKind::None),
        "text" => Some(FieldKind::Text),
        "int" | "integer" => Some(FieldKind::Integer),
        "float" => Some(FieldKind::Float),
        "date" => Some(FieldKind::DateTime),
        "id" => Some(FieldKind::Id),
        "id_auto" => Some(FieldKind::IdAuto),
        "struct" => Some(FieldKind::Struct),
        "bool" => Some(FieldKind::Bool),
        _ => None,
    }
}

fn parse_weight(v: &Value) -> Result<WeightInterval, String> {
    serde_json::from_value(v.clone()).map_err(|e| e.to_string())
}

const fn json_kind_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub enum MatchMode {
    FullText,
    Exact,
    Both,
}

// Array inside Array inside Array... max
const MAX_ARRAY_DEPTH: u32 = 3;

// arrays should have one subfield + max 3 + numbers cant be exact=false
fn validate_field(field: &FieldPolicy, array_depth: u32) -> io::Result<()> {
    if field.weight.min > field.weight.max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid weight range for '{}'", field.full_path),
        ));
    }
    if field.kind == FieldKind::Struct {
        let depth = if field.repeated {
            array_depth + 1
        } else {
            array_depth
        };
        if field.subfields.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Struct '{}' must declare at least one subfield", field.name),
            ));
        }
        if depth > MAX_ARRAY_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "field '{}' nests deeper than {MAX_ARRAY_DEPTH} array levels",
                    field.name
                ),
            ));
        }
        for sub in &field.subfields {
            validate_field(sub, depth)?;
        }
    } else if field.vector && field.kind != FieldKind::Text {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "field '{}' has $vector = true, but only text fields can be vector-indexed",
                field.name
            ),
        ));
    } else if field.kind == FieldKind::Bool && (field.searchable || field.exact.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bool field '{}' cannot be searchable or exact", field.name),
        ));
    } else if matches!(
        field.kind,
        FieldKind::Integer | FieldKind::Float | FieldKind::DateTime
    ) && field.exact.is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "field '{}': $exact is not configurable for {} fields",
                field.name,
                field.kind.label()
            ),
        ));
    } else if matches!(field.kind, FieldKind::Id | FieldKind::IdAuto)
        && field.searchable
        && field.exact.is_none()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "field '{}': searchable id fields need an exact mode",
                field.name
            ),
        ));
    }

    if field.kind == FieldKind::DateTime && field.date_format.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("date field '{}' requires a $format", field.full_path),
        ));
    }

    Ok(())
}

fn stamp_field(
    field: &mut FieldPolicy,
    prefix: &str,
    array_depth: u32,
    registry: &mut FieldRegistry,
) {
    let full = if prefix.is_empty() {
        field.name.clone()
    } else {
        format!("{prefix}/{}", field.name)
    };
    field.full_path.clone_from(&full);

    if field.kind == FieldKind::Struct {
        //bug fix
        let d = if field.repeated {
            array_depth + 1
        } else {
            array_depth
        };
        field.depth = d;
        for sub in &mut field.subfields {
            stamp_field(sub, &full, d, registry);
        }
    } else {
        //INFO: flat repeated TEXT arrays get flattened docID + gap
        //repeated numeric/bool arrays stay row-keyed for sort/filter
        field.row_keyed = array_depth > 0
            || (field.repeated
                && !matches!(
                    field.kind,
                    FieldKind::Text | FieldKind::Id | FieldKind::IdAuto
                ));
        field.depth = if field.repeated { 1 } else { array_depth };
        registry.resolve(&full);
        if field.has_exact_index() {
            registry.resolve_exact(&full);
        }
    }
}
fn stamp_link_keys(fields: &mut [FieldPolicy]) {
    fn targets(fields: &[FieldPolicy], out: &mut Vec<String>) {
        for f in fields {
            out.extend(f.link.clone());
            targets(&f.subfields, out);
        }
    }
    fn stamp(fields: &mut [FieldPolicy], modes: &HashMap<String, ExactMode>) {
        for f in fields {
            f.link_key = f.link.as_ref().and_then(|t| modes.get(t).copied());
            stamp(&mut f.subfields, modes);
        }
    }
    let mut names = Vec::new();
    targets(fields, &mut names);
    let mut modes = HashMap::new();
    for f in fields.iter() {
        if let (true, Some(mode)) = (names.contains(&f.name), f.exact) {
            modes.insert(f.name.clone(), mode);
        }
    }
    stamp(fields, &modes);
    for f in fields.iter_mut().filter(|f| f.link.is_none() && modes.contains_key(&f.name)) {
        f.link_key = f.exact;
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FieldRegistry {
    next_id: XPathId,
    ids: BTreeMap<String, XPathId>,
    #[serde(default)]
    exact_ids: BTreeMap<String, XPathId>,
}

impl FieldRegistry {
    const fn new() -> Self {
        Self {
            next_id: 1,
            ids: BTreeMap::new(),
            exact_ids: BTreeMap::new(),
        }
    }

    fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::new());
        }
        let contents = fs::read_to_string(path)?;
        let mut registry: Self = serde_json::from_str(&contents)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let max_assigned = registry.ids.values().copied().max().unwrap_or(0);
        let max_exact = registry.exact_ids.values().copied().max().unwrap_or(0);

        registry.next_id = registry.next_id.max(max_assigned + 1).max(max_exact + 1);
        Ok(registry)
    }

    fn resolve_exact(&mut self, name: &str) -> XPathId {
        if let Some(&id) = self.exact_ids.get(name) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.exact_ids.insert(name.to_owned(), id);
        id
    }

    fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let contents = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp_path = path.with_file_name(format!(
            "{}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        fs::write(&tmp_path, contents)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    fn resolve(&mut self, name: &str) -> XPathId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.ids.insert(name.to_owned(), id);
        id
    }

    fn get(&self, name: &str) -> Option<XPathId> {
        self.ids.get(name).copied()
    }

    fn len(&self) -> usize {
        self.ids.len() + self.exact_ids.len()
    }

    fn get_exact(&self, name: &str) -> Option<XPathId> {
        self.exact_ids.get(name).copied()
    }
}

impl Default for FieldRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// helper to write the pretty + full policy
struct Full<'a>(&'a IndexPolicy);
impl Serialize for Full<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        if !self.0.analyzers.is_empty() {
            m.serialize_entry("analyzers", &self.0.analyzers)?;
        }
        let document: BTreeMap<&str, FullField<'_>> = self
            .0
            .fields
            .iter()
            .map(|f| (f.name.as_str(), FullField(f)))
            .collect();
        m.serialize_entry("document", &document)?;
        m.end()
    }
}

struct FullField<'a>(&'a FieldPolicy);
impl Serialize for FullField<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let f = self.0;
        let mut m = s.serialize_map(None)?;
        if f.kind != FieldKind::Struct {
            m.serialize_entry("$type", &f.kind)?;
        }
        m.serialize_entry("$searchable", &f.searchable)?;
        m.serialize_entry("$list", &f.list)?;
        m.serialize_entry("$weight", &f.weight)?;
        if let Some(a) = &f.analyzer {
            m.serialize_entry("$analyzer", a)?;
        }

        if let Some(mode) = f.exact {
            m.serialize_entry("$exact", mode.as_str())?;
        }
        if let Some(target) = &f.link {
            m.serialize_entry("$link", target)?;
        }
        m.serialize_entry("$repeated", &f.repeated)?;
        m.serialize_entry("$full_path", &f.full_path)?;
        m.serialize_entry("$row_keyed", &f.row_keyed)?;
        m.serialize_entry("$depth", &f.depth)?;
        m.serialize_entry("$vector", &f.vector)?;
        for sub in &f.subfields {
            m.serialize_entry(&sub.name, &FullField(sub))?;
        }

        m.end()
    }
}

fn reject_unknown_setting(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
    field: &str,
) -> Result<(), String> {
    for key in obj.keys() {
        if key.starts_with('$') && !allowed.contains(&key.as_str()) {
            return Err(format!(
                "field '{field}': unknown option '{key}' (valid: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}
