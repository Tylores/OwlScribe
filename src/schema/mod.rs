pub mod json_model;
pub mod json_schema;
pub mod nsd;
pub mod xsd;

use crate::ontology::mcguinness_builder::{
    ClassDefinition, DataPropertyDefinition, IndividualDefinition, ObjectPropertyDefinition,
    PropertyRestrictionDefinition,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaFormat {
    Auto,
    Xsd,
    Nsd,
    JsonSchema,
    JsonModel,
}

impl Default for SchemaFormat {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaSourceSummary {
    pub path: String,
    pub detected_format: SchemaFormat,
    pub namespace: Option<String>,
    pub class_count: usize,
    pub object_property_count: usize,
    pub data_property_count: usize,
    pub enum_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaModuleInfo {
    pub module_id: String,
    pub namespace: Option<String>,
    pub description: Option<String>,
    pub class_count: usize,
    pub object_property_count: usize,
    pub data_property_count: usize,
    pub enum_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SchemaClassDef {
    pub name: String,
    pub module: Option<String>,
    pub namespace: Option<String>,
    pub parent_class: Option<String>,
    pub is_abstract: bool,
    pub description: Option<String>,
    pub synonyms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SchemaObjectPropertyDef {
    pub name: String,
    pub module: Option<String>,
    pub domain: Option<String>,
    pub range: Option<String>,
    pub min_cardinality: Option<u32>,
    pub max_cardinality: Option<u32>,
    pub presence_condition: Option<String>,
    pub functional_constraint: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SchemaDataPropertyDef {
    pub name: String,
    pub module: Option<String>,
    pub domain: Option<String>,
    pub xsd_datatype: String,
    pub unit: Option<String>,
    pub min_cardinality: Option<u32>,
    pub max_cardinality: Option<u32>,
    pub presence_condition: Option<String>,
    pub functional_constraint: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SchemaEnumMember {
    pub name: String,
    pub ordinal: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SchemaEnumerationDef {
    pub name: String,
    pub module: Option<String>,
    pub namespace: Option<String>,
    pub description: Option<String>,
    pub members: Vec<SchemaEnumMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SupportingSchemaFilter {
    #[serde(default)]
    pub namespaces: Option<Vec<String>>,
    #[serde(default)]
    pub modules: Option<Vec<String>>,
    #[serde(default)]
    pub name_prefixes: Option<Vec<String>>,
    #[serde(default)]
    pub root_types: Option<Vec<String>>,
}

impl SupportingSchemaFilter {
    pub fn is_empty(&self) -> bool {
        let ns_empty = self.namespaces.as_ref().map_or(true, Vec::is_empty);
        let mod_empty = self.modules.as_ref().map_or(true, Vec::is_empty);
        let pref_empty = self.name_prefixes.as_ref().map_or(true, Vec::is_empty);
        let root_empty = self.root_types.as_ref().map_or(true, Vec::is_empty);
        ns_empty && mod_empty && pref_empty && root_empty
    }
}

#[derive(Debug, Clone, Default)]
pub struct StagedSchemaDefinitions {
    pub classes: Vec<ClassDefinition>,
    pub object_properties: Vec<ObjectPropertyDefinition>,
    pub data_properties: Vec<DataPropertyDefinition>,
    pub individuals: Vec<IndividualDefinition>,
    pub restrictions: Vec<PropertyRestrictionDefinition>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SupportingSchemaContext {
    pub sources: Vec<SchemaSourceSummary>,
    pub modules: Vec<SchemaModuleInfo>,
    pub classes: Vec<SchemaClassDef>,
    pub object_properties: Vec<SchemaObjectPropertyDef>,
    pub data_properties: Vec<SchemaDataPropertyDef>,
    pub enumerations: Vec<SchemaEnumerationDef>,
}

impl SupportingSchemaContext {
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
            && self.object_properties.is_empty()
            && self.data_properties.is_empty()
            && self.enumerations.is_empty()
    }

    pub fn merge(&mut self, other: SupportingSchemaContext) {
        for src in other.sources {
            if !self.sources.iter().any(|s| s.path == src.path) {
                self.sources.push(src);
            }
        }

        for cls in other.classes {
            if let Some(existing) = self
                .classes
                .iter_mut()
                .find(|c| c.name.eq_ignore_ascii_case(&cls.name))
            {
                if existing.parent_class.is_none() {
                    existing.parent_class = cls.parent_class;
                }
                existing.description = merge_descriptions(
                    existing.description.as_deref(),
                    cls.description.as_deref(),
                );
                for syn in cls.synonyms {
                    if !existing
                        .synonyms
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&syn))
                    {
                        existing.synonyms.push(syn);
                    }
                }
            } else {
                self.classes.push(cls);
            }
        }

        for op in other.object_properties {
            let dup = self.object_properties.iter_mut().find(|p| {
                p.name.eq_ignore_ascii_case(&op.name)
                    && opt_eq_ci(p.domain.as_deref(), op.domain.as_deref())
            });
            if let Some(existing) = dup {
                if existing.range.is_none() {
                    existing.range = op.range;
                }
                existing.description = merge_descriptions(
                    existing.description.as_deref(),
                    op.description.as_deref(),
                );
            } else {
                self.object_properties.push(op);
            }
        }

        for dp in other.data_properties {
            let dup = self.data_properties.iter_mut().find(|p| {
                p.name.eq_ignore_ascii_case(&dp.name)
                    && opt_eq_ci(p.domain.as_deref(), dp.domain.as_deref())
            });
            if let Some(existing) = dup {
                if existing.unit.is_none() {
                    existing.unit = dp.unit;
                }
                existing.description = merge_descriptions(
                    existing.description.as_deref(),
                    dp.description.as_deref(),
                );
            } else {
                self.data_properties.push(dp);
            }
        }

        for en in other.enumerations {
            if let Some(existing) = self
                .enumerations
                .iter_mut()
                .find(|e| e.name.eq_ignore_ascii_case(&en.name))
            {
                existing.description = merge_descriptions(
                    existing.description.as_deref(),
                    en.description.as_deref(),
                );
                for mem in en.members {
                    if !existing
                        .members
                        .iter()
                        .any(|m| m.name.eq_ignore_ascii_case(&mem.name))
                    {
                        existing.members.push(mem);
                    }
                }
            } else {
                self.enumerations.push(en);
            }
        }

        self.rebuild_modules();
    }

    pub fn rebuild_modules(&mut self) {
        let mut map: BTreeMap<String, SchemaModuleInfo> = BTreeMap::new();

        for cls in &self.classes {
            let mod_id = cls
                .module
                .as_deref()
                .unwrap_or("default")
                .to_string();
            let entry = map.entry(mod_id.clone()).or_insert_with(|| SchemaModuleInfo {
                module_id: mod_id,
                namespace: cls.namespace.clone(),
                description: None,
                class_count: 0,
                object_property_count: 0,
                data_property_count: 0,
                enum_count: 0,
            });
            entry.class_count += 1;
            if entry.namespace.is_none() {
                entry.namespace = cls.namespace.clone();
            }
        }

        for op in &self.object_properties {
            let mod_id = op.module.as_deref().unwrap_or("default").to_string();
            let entry = map.entry(mod_id.clone()).or_insert_with(|| SchemaModuleInfo {
                module_id: mod_id,
                namespace: None,
                description: None,
                class_count: 0,
                object_property_count: 0,
                data_property_count: 0,
                enum_count: 0,
            });
            entry.object_property_count += 1;
        }

        for dp in &self.data_properties {
            let mod_id = dp.module.as_deref().unwrap_or("default").to_string();
            let entry = map.entry(mod_id.clone()).or_insert_with(|| SchemaModuleInfo {
                module_id: mod_id,
                namespace: None,
                description: None,
                class_count: 0,
                object_property_count: 0,
                data_property_count: 0,
                enum_count: 0,
            });
            entry.data_property_count += 1;
        }

        for en in &self.enumerations {
            let mod_id = en.module.as_deref().unwrap_or("default").to_string();
            let entry = map.entry(mod_id.clone()).or_insert_with(|| SchemaModuleInfo {
                module_id: mod_id,
                namespace: en.namespace.clone(),
                description: None,
                class_count: 0,
                object_property_count: 0,
                data_property_count: 0,
                enum_count: 0,
            });
            entry.enum_count += 1;
        }

        self.modules = map.into_values().collect();
    }

    /// Returns a filtered sub-context including transitive dependencies (referenced range classes,
    /// ancestor parent classes, and referenced enumerations) so filtered sub-schemas remain self-contained.
    pub fn filtered(&self, filter: &SupportingSchemaFilter) -> SupportingSchemaContext {
        if filter.is_empty() {
            return self.clone();
        }

        let mut selected_classes: BTreeSet<String> = BTreeSet::new();
        let mut selected_enums: BTreeSet<String> = BTreeSet::new();

        let matches_meta = |name: &str, module: Option<&str>, ns: Option<&str>| -> bool {
            let ns_ok = filter.namespaces.as_ref().map_or(false, |list| {
                !list.is_empty()
                    && ns.map_or(false, |n| {
                        list.iter()
                            .any(|q| n.to_lowercase().contains(&q.to_lowercase()))
                    })
            });
            let mod_ok = filter.modules.as_ref().map_or(false, |list| {
                !list.is_empty()
                    && module.map_or(false, |m| {
                        list.iter().any(|q| m.eq_ignore_ascii_case(q))
                    })
            });
            let pref_ok = filter.name_prefixes.as_ref().map_or(false, |list| {
                !list.is_empty()
                    && list
                        .iter()
                        .any(|p| name.to_lowercase().starts_with(&p.to_lowercase()))
            });
            ns_ok || mod_ok || pref_ok
        };

        let has_non_root_criteria = filter.namespaces.as_ref().map_or(false, |v| !v.is_empty())
            || filter.modules.as_ref().map_or(false, |v| !v.is_empty())
            || filter
                .name_prefixes
                .as_ref()
                .map_or(false, |v| !v.is_empty());

        if has_non_root_criteria {
            for cls in &self.classes {
                if matches_meta(&cls.name, cls.module.as_deref(), cls.namespace.as_deref()) {
                    selected_classes.insert(cls.name.to_lowercase());
                }
            }
            for en in &self.enumerations {
                if matches_meta(&en.name, en.module.as_deref(), en.namespace.as_deref()) {
                    selected_enums.insert(en.name.to_lowercase());
                }
            }
        }

        if let Some(ref roots) = filter.root_types {
            if !roots.is_empty() {
                let mut queue: VecDeque<String> = VecDeque::new();
                for r in roots {
                    let lower = r.to_lowercase();
                    if self.classes.iter().any(|c| c.name.to_lowercase() == lower) {
                        if selected_classes.insert(lower.clone()) {
                            queue.push_back(lower);
                        }
                    } else if self
                        .enumerations
                        .iter()
                        .any(|e| e.name.to_lowercase() == lower)
                    {
                        selected_enums.insert(lower);
                    }
                }

                // Expand downward to all transitive subclasses of root_types
                while let Some(curr) = queue.pop_front() {
                    for cls in &self.classes {
                        if let Some(ref parent) = cls.parent_class {
                            if parent.to_lowercase() == curr {
                                let sub_low = cls.name.to_lowercase();
                                if selected_classes.insert(sub_low.clone()) {
                                    queue.push_back(sub_low);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Expand upward to ancestor classes AND across object property ranges (e.g. LN -> CDC -> SubCDC/Enum)
        let mut closure_queue: VecDeque<String> = selected_classes.iter().cloned().collect();
        while let Some(curr) = closure_queue.pop_front() {
            if let Some(cls) = self.classes.iter().find(|c| c.name.to_lowercase() == curr) {
                if let Some(ref parent) = cls.parent_class {
                    let p_low = parent.to_lowercase();
                    if self.classes.iter().any(|c| c.name.to_lowercase() == p_low)
                        && selected_classes.insert(p_low.clone())
                    {
                        closure_queue.push_back(p_low);
                    }
                }
            }

            for op in &self.object_properties {
                if op
                    .domain
                    .as_deref()
                    .map_or(false, |d| d.to_lowercase() == curr)
                {
                    if let Some(ref rng) = op.range {
                        let r_low = rng.to_lowercase();
                        if self.classes.iter().any(|c| c.name.to_lowercase() == r_low) {
                            if selected_classes.insert(r_low.clone()) {
                                closure_queue.push_back(r_low);
                            }
                        } else if self
                            .enumerations
                            .iter()
                            .any(|e| e.name.to_lowercase() == r_low)
                        {
                            selected_enums.insert(r_low);
                        }
                    }
                }
            }
        }

        let classes: Vec<SchemaClassDef> = self
            .classes
            .iter()
            .filter(|c| selected_classes.contains(&c.name.to_lowercase()))
            .cloned()
            .collect();

        let object_properties: Vec<SchemaObjectPropertyDef> = self
            .object_properties
            .iter()
            .filter(|p| {
                p.domain
                    .as_deref()
                    .map_or(false, |d| selected_classes.contains(&d.to_lowercase()))
                    || matches_meta(&p.name, p.module.as_deref(), None)
            })
            .cloned()
            .collect();

        for op in &object_properties {
            if let Some(ref rng) = op.range {
                let r_low = rng.to_lowercase();
                if self
                    .enumerations
                    .iter()
                    .any(|e| e.name.to_lowercase() == r_low)
                {
                    selected_enums.insert(r_low);
                }
            }
        }

        let data_properties: Vec<SchemaDataPropertyDef> = self
            .data_properties
            .iter()
            .filter(|p| {
                p.domain
                    .as_deref()
                    .map_or(false, |d| selected_classes.contains(&d.to_lowercase()))
                    || matches_meta(&p.name, p.module.as_deref(), None)
            })
            .cloned()
            .collect();

        let enumerations: Vec<SchemaEnumerationDef> = self
            .enumerations
            .iter()
            .filter(|e| selected_enums.contains(&e.name.to_lowercase()))
            .cloned()
            .collect();

        let mut sub = SupportingSchemaContext {
            sources: self.sources.clone(),
            modules: Vec::new(),
            classes,
            object_properties,
            data_properties,
            enumerations,
        };
        sub.rebuild_modules();
        sub
    }

    pub fn to_ontology_definitions(&self) -> StagedSchemaDefinitions {
        let mut out = StagedSchemaDefinitions::default();

        for cls in &self.classes {
            let mut notes = Vec::new();
            if cls.is_abstract {
                notes.push("[Abstract]".to_string());
            }
            if let Some(ref m) = cls.module {
                if m != "default" {
                    notes.push(format!("[Module: {}]", m));
                }
            }
            if let Some(ref desc) = cls.description {
                if !desc.trim().is_empty() {
                    notes.push(desc.trim().to_string());
                }
            }
            let comment = if notes.is_empty() {
                None
            } else {
                Some(notes.join(" "))
            };

            out.classes.push(ClassDefinition {
                name: cls.name.clone(),
                parent_class: cls.parent_class.clone(),
                comment,
            });
        }

        for en in &self.enumerations {
            let comment = match &en.description {
                Some(d) if !d.trim().is_empty() => Some(format!("[Enumeration] {}", d.trim())),
                _ => Some(format!("Enumerated type {}", en.name)),
            };

            if !out
                .classes
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(&en.name))
            {
                out.classes.push(ClassDefinition {
                    name: en.name.clone(),
                    parent_class: None,
                    comment,
                });
            }

            for mem in &en.members {
                let ind_name = if mem.name.to_lowercase().starts_with(&en.name.to_lowercase()) {
                    mem.name.clone()
                } else {
                    format!("{}_{}", en.name, mem.name)
                };
                let mut mem_notes = Vec::new();
                if let Some(ref ord) = mem.ordinal {
                    mem_notes.push(format!("[Ordinal: {}]", ord));
                }
                if let Some(ref d) = mem.description {
                    if !d.trim().is_empty() {
                        mem_notes.push(d.trim().to_string());
                    }
                }
                let ind_comment = if mem_notes.is_empty() {
                    None
                } else {
                    Some(mem_notes.join(" "))
                };
                out.individuals.push(IndividualDefinition {
                    name: ind_name,
                    class_name: en.name.clone(),
                    comment: ind_comment,
                });
            }
        }

        // Disambiguate property names when different domains share a generic name with conflicting ranges,
        // or coalesce domain/range cleanly while attaching class-level OWL restrictions for each domain!
        let mut op_name_counts: BTreeMap<String, usize> = BTreeMap::new();
        for op in &self.object_properties {
            *op_name_counts.entry(op.name.to_lowercase()).or_insert(0) += 1;
        }

        for op in &self.object_properties {
            let prop_name = if op_name_counts
                .get(&op.name.to_lowercase())
                .copied()
                .unwrap_or(0)
                > 1
            {
                // Check if all occurrences share the same range; if not, qualify with domain if available
                let ranges_differ = self.object_properties.iter().any(|other| {
                    other.name.eq_ignore_ascii_case(&op.name)
                        && !opt_eq_ci(other.range.as_deref(), op.range.as_deref())
                });
                if ranges_differ {
                    if let Some(ref dom) = op.domain {
                        format!("{}_{}", dom, op.name)
                    } else {
                        op.name.clone()
                    }
                } else {
                    op.name.clone()
                }
            } else {
                op.name.clone()
            };

            let comment = format_property_comment(
                op.description.as_deref(),
                op.presence_condition.as_deref(),
                op.functional_constraint.as_deref(),
                None,
            );

            let single_owner = op_name_counts
                .get(&op.name.to_lowercase())
                .copied()
                .unwrap_or(0)
                <= 1
                || prop_name != op.name;

            if !out
                .object_properties
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(&prop_name))
            {
                out.object_properties.push(ObjectPropertyDefinition {
                    name: prop_name.clone(),
                    domain: if single_owner {
                        op.domain.clone()
                    } else {
                        None
                    },
                    range: op.range.clone(),
                    comment,
                });
            }

            if let (Some(ref dom), Some(ref rng)) = (&op.domain, &op.range) {
                if op.min_cardinality.unwrap_or(0) > 0 || op.max_cardinality.is_some() {
                    out.restrictions.push(PropertyRestrictionDefinition {
                        class_name: dom.clone(),
                        property_name: prop_name,
                        is_object_property: true,
                        target: rng.clone(),
                        min_cardinality: op.min_cardinality,
                        max_cardinality: op.max_cardinality,
                    });
                }
            }
        }

        let mut dp_name_counts: BTreeMap<String, usize> = BTreeMap::new();
        for dp in &self.data_properties {
            *dp_name_counts.entry(dp.name.to_lowercase()).or_insert(0) += 1;
        }

        for dp in &self.data_properties {
            let prop_name = if dp_name_counts
                .get(&dp.name.to_lowercase())
                .copied()
                .unwrap_or(0)
                > 1
            {
                let types_differ = self.data_properties.iter().any(|other| {
                    other.name.eq_ignore_ascii_case(&dp.name)
                        && !other.xsd_datatype.eq_ignore_ascii_case(&dp.xsd_datatype)
                });
                if types_differ {
                    if let Some(ref dom) = dp.domain {
                        format!("{}_{}", dom, dp.name)
                    } else {
                        dp.name.clone()
                    }
                } else {
                    dp.name.clone()
                }
            } else {
                dp.name.clone()
            };

            let comment = format_property_comment(
                dp.description.as_deref(),
                dp.presence_condition.as_deref(),
                dp.functional_constraint.as_deref(),
                dp.unit.as_deref(),
            );

            let single_owner = dp_name_counts
                .get(&dp.name.to_lowercase())
                .copied()
                .unwrap_or(0)
                <= 1
                || prop_name != dp.name;

            if !out
                .data_properties
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(&prop_name))
            {
                out.data_properties.push(DataPropertyDefinition {
                    name: prop_name.clone(),
                    domain: if single_owner {
                        dp.domain.clone()
                    } else {
                        None
                    },
                    range: Some(dp.xsd_datatype.clone()),
                    comment,
                });
            }

            if let Some(ref dom) = dp.domain {
                if dp.min_cardinality.unwrap_or(0) > 0 || dp.max_cardinality.is_some() {
                    out.restrictions.push(PropertyRestrictionDefinition {
                        class_name: dom.clone(),
                        property_name: prop_name,
                        is_object_property: false,
                        target: dp.xsd_datatype.clone(),
                        min_cardinality: dp.min_cardinality,
                        max_cardinality: dp.max_cardinality,
                    });
                }
            }
        }

        out
    }

    pub fn find_class(&self, term: &str) -> Option<&SchemaClassDef> {
        let norm = normalize_lookup(term);
        self.classes.iter().find(|c| {
            normalize_lookup(&c.name) == norm
                || c.synonyms.iter().any(|s| normalize_lookup(s) == norm)
        })
    }

    pub fn find_object_property(&self, term: &str) -> Option<&SchemaObjectPropertyDef> {
        let norm = normalize_lookup(term);
        self.object_properties
            .iter()
            .find(|p| normalize_lookup(&p.name) == norm)
    }

    pub fn find_data_property(&self, term: &str) -> Option<&SchemaDataPropertyDef> {
        let norm = normalize_lookup(term);
        self.data_properties
            .iter()
            .find(|p| normalize_lookup(&p.name) == norm)
    }

    pub fn find_enum(&self, term: &str) -> Option<&SchemaEnumerationDef> {
        let norm = normalize_lookup(term);
        self.enumerations
            .iter()
            .find(|e| normalize_lookup(&e.name) == norm)
    }
}

pub struct SupportingSchemaLoader;

impl SupportingSchemaLoader {
    pub fn load_paths(
        paths: &[PathBuf],
        format_hint: Option<SchemaFormat>,
    ) -> Result<SupportingSchemaContext> {
        let expanded_files = Self::expand_paths(paths)?;
        if expanded_files.is_empty() {
            return Err(anyhow::anyhow!(
                "No supporting schema files (.xsd, .nsd, .json) found in supplied paths"
            ));
        }

        let hint = format_hint.unwrap_or(SchemaFormat::Auto);
        let mut combined = SupportingSchemaContext::default();
        let mut nsd_batch: Vec<(PathBuf, String)> = Vec::new();

        for file_path in expanded_files {
            let content = std::fs::read_to_string(&file_path).with_context(|| {
                format!(
                    "Failed to read supporting schema file '{}'",
                    file_path.display()
                )
            })?;

            let detected = match hint {
                SchemaFormat::Auto => Self::detect_format(&file_path, &content)?,
                explicit => explicit,
            };

            match detected {
                SchemaFormat::Nsd => {
                    nsd_batch.push((file_path, content));
                }
                SchemaFormat::Xsd => {
                    let ctx = xsd::parse_xsd_str(&content, &file_path.to_string_lossy())?;
                    combined.merge(ctx);
                }
                SchemaFormat::JsonSchema => {
                    let ctx =
                        json_schema::parse_json_schema_str(&content, &file_path.to_string_lossy())?;
                    combined.merge(ctx);
                }
                SchemaFormat::JsonModel => {
                    let ctx =
                        json_model::parse_json_model_str(&content, &file_path.to_string_lossy())?;
                    combined.merge(ctx);
                }
                SchemaFormat::Auto => {}
            }
        }

        if !nsd_batch.is_empty() {
            let refs: Vec<(&str, &str)> = nsd_batch
                .iter()
                .map(|(p, c)| (p.to_str().unwrap_or("nsd"), c.as_str()))
                .collect();
            let nsd_ctx = nsd::parse_nsd_sources(&refs)?;
            combined.merge(nsd_ctx);
        }

        combined.rebuild_modules();
        Ok(combined)
    }

    fn expand_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for p in paths {
            if !p.exists() {
                return Err(anyhow::anyhow!(
                    "Supporting schema path does not exist: '{}'",
                    p.display()
                ));
            }
            if p.is_file() {
                files.push(p.clone());
            } else if p.is_dir() {
                Self::collect_dir_schemas(p, &mut files)?;
            }
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    fn collect_dir_schemas(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let entries = std::fs::read_dir(dir)
            .with_context(|| format!("Failed to read schema directory '{}'", dir.display()))?;
        for entry_res in entries {
            let entry = entry_res?;
            let path = entry.path();
            if path.is_dir() {
                Self::collect_dir_schemas(&path, out)?;
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let low = ext.to_lowercase();
                if matches!(low.as_str(), "xsd" | "nsd" | "json") {
                    out.push(path);
                }
            }
        }
        Ok(())
    }

    pub fn detect_format(path: &Path, content: &str) -> Result<SchemaFormat> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let trimmed = content.trim();

        if ext == "nsd" {
            return Ok(SchemaFormat::Nsd);
        }
        if ext == "xsd" {
            return Ok(SchemaFormat::Xsd);
        }

        if trimmed.starts_with('<') {
            let header: String = trimmed.chars().take(2048).collect();
            if header.contains("<NS")
                || header.contains("<NSD")
                || header.contains("<LNClasses")
                || header.contains("<CDCs")
                || header.contains("<Docs")
                || header.contains("iec.ch/61850")
            {
                if header.contains("XMLSchema")
                    && (header.contains(":schema") || header.contains("<schema"))
                {
                    return Ok(SchemaFormat::Xsd);
                }
                return Ok(SchemaFormat::Nsd);
            }
            if header.contains(":schema")
                || header.contains("<schema")
                || header.contains("XMLSchema")
            {
                return Ok(SchemaFormat::Xsd);
            }
        }

        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if val.get("$schema").is_some()
                    || val.get("$defs").is_some()
                    || val.get("definitions").is_some()
                    || val
                        .get("components")
                        .and_then(|c| c.get("schemas"))
                        .is_some()
                    || (val.get("type").and_then(|t| t.as_str()) == Some("object")
                        && val.get("properties").is_some())
                {
                    return Ok(SchemaFormat::JsonSchema);
                }
                return Ok(SchemaFormat::JsonModel);
            }
        }

        Err(anyhow::anyhow!(
            "Unable to auto-detect supporting schema format for '{}'",
            path.display()
        ))
    }
}

pub fn normalize_xsd_datatype(raw_type: &str) -> String {
    let local = strip_prefix_or_iri(raw_type);
    match local.to_lowercase().as_str() {
        "string" | "visstring255" | "visstring64" | "visstring65" | "visstring129"
        | "unicodestring255" | "objref" | "objectreference" | "phycomaddr" | "mmsstring"
        | "normalizedstring" | "token" | "ncname" | "id" | "anyuri" | "eui48" | "eui64" => {
            "xsd:string".to_string()
        }
        "boolean" | "bool" | "check" => "xsd:boolean".to_string(),
        "float" | "float32" => "xsd:float".to_string(),
        "double" | "float64" | "number" => "xsd:double".to_string(),
        "decimal" => "xsd:decimal".to_string(),
        "int" | "int32" | "sint32" => "xsd:int".to_string(),
        "short" | "int16" | "sint16" | "sunssf" => "xsd:short".to_string(),
        "byte" | "int8" => "xsd:byte".to_string(),
        "long" | "int64" | "int128" => "xsd:long".to_string(),
        "unsignedint" | "uint32" | "int32u" | "acc32" | "count" | "bitfield32" => {
            "xsd:unsignedInt".to_string()
        }
        "unsignedshort" | "uint16" | "int16u" | "acc16" | "bitfield16" | "pad" => {
            "xsd:unsignedShort".to_string()
        }
        "unsignedbyte" | "uint8" | "int8u" => "xsd:unsignedByte".to_string(),
        "unsignedlong" | "uint64" | "int64u" | "acc64" => "xsd:unsignedLong".to_string(),
        "integer" | "positiveinteger" | "nonnegativeinteger" => "xsd:integer".to_string(),
        "datetime" | "timestamp" | "timeStamp" | "entrytime" => "xsd:dateTime".to_string(),
        "date" => "xsd:date".to_string(),
        "time" => "xsd:time".to_string(),
        "hexbinary" | "octet64" | "quality" | "trgops" | "optflds" => "xsd:hexBinary".to_string(),
        "base64binary" => "xsd:base64Binary".to_string(),
        _ => "xsd:string".to_string(),
    }
}

pub fn is_builtin_scalar_type(raw_type: &str) -> bool {
    let local = strip_prefix_or_iri(raw_type).to_lowercase();
    matches!(
        local.as_str(),
        "string"
            | "normalizedstring"
            | "token"
            | "language"
            | "nmTOKEN"
            | "name"
            | "ncname"
            | "id"
            | "idref"
            | "anyuri"
            | "qname"
            | "boolean"
            | "bool"
            | "float"
            | "float32"
            | "double"
            | "float64"
            | "decimal"
            | "number"
            | "integer"
            | "positiveinteger"
            | "nonnegativeinteger"
            | "negativeinteger"
            | "nonpositiveinteger"
            | "int"
            | "int8"
            | "int16"
            | "int24"
            | "int32"
            | "int64"
            | "int128"
            | "long"
            | "short"
            | "byte"
            | "unsignedlong"
            | "unsignedint"
            | "unsignedshort"
            | "unsignedbyte"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "int8u"
            | "int16u"
            | "int24u"
            | "int32u"
            | "int64u"
            | "acc16"
            | "acc32"
            | "acc64"
            | "sunssf"
            | "pad"
            | "datetime"
            | "date"
            | "time"
            | "duration"
            | "gyear"
            | "gyearmonth"
            | "gmonth"
            | "gmonthday"
            | "gday"
            | "hexbinary"
            | "base64binary"
            | "anytype"
            | "anysimpletype"
            | "visstring255"
            | "visstring64"
            | "visstring65"
            | "visstring129"
            | "unicodestring255"
            | "octet64"
            | "timestamp"
            | "entrytime"
            | "quality"
            | "check"
            | "objref"
            | "objectreference"
            | "phycomaddr"
            | "trgops"
            | "optflds"
    )
}

pub fn strip_prefix_or_iri(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(pos) = trimmed.rfind('#') {
        &trimmed[pos + 1..]
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if let Some(pos) = trimmed.rfind('/') {
            &trimmed[pos + 1..]
        } else {
            trimmed
        }
    } else if let Some(pos) = trimmed.rfind(':') {
        &trimmed[pos + 1..]
    } else {
        trimmed
    }
}

pub fn merge_descriptions(existing: Option<&str>, incoming: Option<&str>) -> Option<String> {
    match (existing.map(str::trim), incoming.map(str::trim)) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
            if a.to_lowercase().contains(&b.to_lowercase()) {
                Some(a.to_string())
            } else if b.to_lowercase().contains(&a.to_lowercase()) {
                Some(b.to_string())
            } else {
                Some(format!("{} | {}", a, b))
            }
        }
        (Some(a), _) if !a.is_empty() => Some(a.to_string()),
        (_, Some(b)) if !b.is_empty() => Some(b.to_string()),
        _ => None,
    }
}

fn format_property_comment(
    desc: Option<&str>,
    pres_cond: Option<&str>,
    fc: Option<&str>,
    unit: Option<&str>,
) -> Option<String> {
    let mut tags = Vec::new();
    if let Some(f) = fc {
        if !f.trim().is_empty() {
            tags.push(format!("[FC: {}]", f.trim()));
        }
    }
    if let Some(pc) = pres_cond {
        if !pc.trim().is_empty() {
            tags.push(format!("[PresCond: {}]", pc.trim()));
        }
    }
    if let Some(u) = unit {
        if !u.trim().is_empty() {
            tags.push(format!("[Unit: {}]", u.trim()));
        }
    }
    if let Some(d) = desc {
        if !d.trim().is_empty() {
            tags.push(d.trim().to_string());
        }
    }
    if tags.is_empty() {
        None
    } else {
        Some(tags.join(" "))
    }
}

fn opt_eq_ci(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        (None, None) => true,
        _ => false,
    }
}

pub fn normalize_lookup(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}
