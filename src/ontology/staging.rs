use crate::ontology::mcguinness_builder::{
    ClassDefinition, ClassMapping, DataPropertyDefinition, IndividualDefinition,
    ObjectPropertyDefinition, PropertyMapping, PropertyRestrictionDefinition,
};
use crate::schema::{merge_descriptions, SupportingSchemaContext, SupportingSchemaFilter};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct StagedOntologyInventory {
    pub classes: Vec<ClassDefinition>,
    pub object_properties: Vec<ObjectPropertyDefinition>,
    pub data_properties: Vec<DataPropertyDefinition>,
    pub individuals: Vec<IndividualDefinition>,
    pub class_mappings: Vec<ClassMapping>,
    pub property_mappings: Vec<PropertyMapping>,
    pub staged_sections: Vec<String>,
    #[serde(default)]
    pub saref_patterns: Vec<String>,
    #[serde(default)]
    pub restrictions: Vec<PropertyRestrictionDefinition>,
    #[serde(default)]
    pub supporting_schema: Option<SupportingSchemaContext>,
}

impl StagedOntologyInventory {
    fn session_file_path() -> PathBuf {
        std::env::temp_dir().join("owlscribe_staged_inventory.json")
    }

    pub fn load_session() -> Self {
        let path = Self::session_file_path();
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(inv) = serde_json::from_str::<StagedOntologyInventory>(&content) {
                    return inv;
                }
            }
        }
        StagedOntologyInventory::default()
    }

    pub fn save_session(&self) {
        let path = Self::session_file_path();
        if let Ok(json_str) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json_str);
        }
    }

    /// Clears staged ontology terms (preserving `supporting_schema` unless `clear_supporting_schema` is called,
    /// so resetting staged terms mid-session does not wipe loaded supporting schemas!).
    pub fn clear(&mut self) {
        self.classes.clear();
        self.object_properties.clear();
        self.data_properties.clear();
        self.individuals.clear();
        self.class_mappings.clear();
        self.property_mappings.clear();
        self.staged_sections.clear();
        self.saref_patterns.clear();
        self.restrictions.clear();
        self.save_session();
    }

    pub fn set_supporting_schema(&mut self, ctx: SupportingSchemaContext) {
        self.supporting_schema = Some(ctx);
        self.save_session();
    }

    pub fn merge_supporting_schema(&mut self, ctx: SupportingSchemaContext) {
        match &mut self.supporting_schema {
            Some(existing) => existing.merge(ctx),
            None => self.supporting_schema = Some(ctx),
        }
        self.save_session();
    }

    pub fn clear_supporting_schema(&mut self) {
        self.supporting_schema = None;
        self.save_session();
    }

    /// Stages classes, properties, individuals, and restrictions from the active `supporting_schema`
    /// (optionally narrowed by `filter`), returning total staged entities added/updated.
    pub fn stage_from_supporting_schema(
        &mut self,
        filter: Option<&SupportingSchemaFilter>,
    ) -> usize {
        let Some(ref schema) = self.supporting_schema else {
            return 0;
        };
        let target_ctx = match filter {
            Some(f) if !f.is_empty() => schema.filtered(f),
            _ => schema.clone(),
        };
        let defs = target_ctx.to_ontology_definitions();
        let total = defs.classes.len()
            + defs.object_properties.len()
            + defs.data_properties.len()
            + defs.individuals.len();

        self.add_classes_raw(defs.classes);
        self.add_object_properties_raw(defs.object_properties);
        self.add_data_properties_raw(defs.data_properties);
        self.add_individuals(defs.individuals);
        self.add_restrictions(defs.restrictions);
        total
    }

    /// Reconciles proposed classes against any active `supporting_schema`:
    /// Schema owns canonical identifier & structural hierarchy (`parent_class`);
    /// PDF/agent `comment` enriches semantics via `merge_descriptions`.
    pub fn add_classes(&mut self, new_classes: Vec<ClassDefinition>) {
        let mut reconciled = Vec::with_capacity(new_classes.len());
        if let Some(ref schema) = self.supporting_schema {
            for mut c in new_classes {
                if let Some(sc) = schema.find_class(&c.name) {
                    c.name = sc.name.clone();
                    if sc.parent_class.is_some() {
                        c.parent_class = sc.parent_class.clone();
                    }
                    let schema_doc = sc.description.as_ref().map(|d| format!("[Schema] {}", d));
                    let pdf_doc = c.comment.as_ref().map(|d| {
                        if d.starts_with("[Schema]") {
                            d.clone()
                        } else {
                            format!("[Spec] {}", d)
                        }
                    });
                    c.comment = merge_descriptions(schema_doc.as_deref(), pdf_doc.as_deref());
                }
                reconciled.push(c);
            }
        } else {
            reconciled = new_classes;
        }
        self.add_classes_raw(reconciled);
    }

    fn add_classes_raw(&mut self, new_classes: Vec<ClassDefinition>) {
        for c in new_classes {
            if let Some(existing) = self
                .classes
                .iter_mut()
                .find(|x| x.name.eq_ignore_ascii_case(&c.name))
            {
                let merged_comment =
                    merge_descriptions(existing.comment.as_deref(), c.comment.as_deref());
                let merged_parent = c.parent_class.or_else(|| existing.parent_class.clone());
                existing.parent_class = merged_parent;
                existing.comment = merged_comment;
            } else {
                self.classes.push(c);
            }
        }
        self.save_session();
    }

    pub fn add_object_properties(&mut self, new_props: Vec<ObjectPropertyDefinition>) {
        let mut reconciled = Vec::with_capacity(new_props.len());
        let mut auto_restrictions = Vec::new();

        if let Some(ref schema) = self.supporting_schema {
            for mut p in new_props {
                if let Some(sp) = schema.find_object_property(&p.name) {
                    p.name = sp.name.clone();
                    if sp.domain.is_some() {
                        p.domain = sp.domain.clone();
                    }
                    if sp.range.is_some() {
                        p.range = sp.range.clone();
                    }
                    p.comment = merge_descriptions(sp.description.as_deref(), p.comment.as_deref());
                    if let (Some(ref dom), Some(ref rng)) = (&sp.domain, &sp.range) {
                        if sp.min_cardinality.unwrap_or(0) > 0 || sp.max_cardinality.is_some() {
                            auto_restrictions.push(PropertyRestrictionDefinition {
                                class_name: dom.clone(),
                                property_name: sp.name.clone(),
                                is_object_property: true,
                                target: rng.clone(),
                                min_cardinality: sp.min_cardinality,
                                max_cardinality: sp.max_cardinality,
                            });
                        }
                    }
                }
                reconciled.push(p);
            }
        } else {
            reconciled = new_props;
        }

        self.add_object_properties_raw(reconciled);
        if !auto_restrictions.is_empty() {
            self.add_restrictions(auto_restrictions);
        }
    }

    fn add_object_properties_raw(&mut self, new_props: Vec<ObjectPropertyDefinition>) {
        for p in new_props {
            if let Some(existing) = self
                .object_properties
                .iter_mut()
                .find(|x| x.name.eq_ignore_ascii_case(&p.name))
            {
                existing.domain = p.domain.or_else(|| existing.domain.clone());
                existing.range = p.range.or_else(|| existing.range.clone());
                existing.comment =
                    merge_descriptions(existing.comment.as_deref(), p.comment.as_deref());
            } else {
                self.object_properties.push(p);
            }
        }
        self.save_session();
    }

    pub fn add_data_properties(&mut self, new_props: Vec<DataPropertyDefinition>) {
        let mut reconciled = Vec::with_capacity(new_props.len());
        let mut auto_restrictions = Vec::new();

        if let Some(ref schema) = self.supporting_schema {
            for mut p in new_props {
                if let Some(sp) = schema.find_data_property(&p.name) {
                    p.name = sp.name.clone();
                    if sp.domain.is_some() {
                        p.domain = sp.domain.clone();
                    }
                    p.range = Some(sp.xsd_datatype.clone());
                    let mut tags = Vec::new();
                    if let Some(ref fc) = sp.functional_constraint {
                        tags.push(format!("[FC: {}]", fc));
                    }
                    if let Some(ref pc) = sp.presence_condition {
                        tags.push(format!("[PresCond: {}]", pc));
                    }
                    if let Some(ref u) = sp.unit {
                        tags.push(format!("[Unit: {}]", u));
                    }
                    if let Some(ref d) = sp.description {
                        tags.push(d.clone());
                    }
                    let schema_note = if tags.is_empty() {
                        None
                    } else {
                        Some(tags.join(" "))
                    };
                    p.comment = merge_descriptions(schema_note.as_deref(), p.comment.as_deref());
                    if let Some(ref dom) = sp.domain {
                        if sp.min_cardinality.unwrap_or(0) > 0 || sp.max_cardinality.is_some() {
                            auto_restrictions.push(PropertyRestrictionDefinition {
                                class_name: dom.clone(),
                                property_name: sp.name.clone(),
                                is_object_property: false,
                                target: sp.xsd_datatype.clone(),
                                min_cardinality: sp.min_cardinality,
                                max_cardinality: sp.max_cardinality,
                            });
                        }
                    }
                }
                reconciled.push(p);
            }
        } else {
            reconciled = new_props;
        }

        self.add_data_properties_raw(reconciled);
        if !auto_restrictions.is_empty() {
            self.add_restrictions(auto_restrictions);
        }
    }

    fn add_data_properties_raw(&mut self, new_props: Vec<DataPropertyDefinition>) {
        for p in new_props {
            if let Some(existing) = self
                .data_properties
                .iter_mut()
                .find(|x| x.name.eq_ignore_ascii_case(&p.name))
            {
                existing.domain = p.domain.or_else(|| existing.domain.clone());
                existing.range = p.range.or_else(|| existing.range.clone());
                existing.comment =
                    merge_descriptions(existing.comment.as_deref(), p.comment.as_deref());
            } else {
                self.data_properties.push(p);
            }
        }
        self.save_session();
    }

    pub fn add_individuals(&mut self, new_indivs: Vec<IndividualDefinition>) {
        for ind in new_indivs {
            if let Some(existing) = self
                .individuals
                .iter_mut()
                .find(|x| x.name.eq_ignore_ascii_case(&ind.name))
            {
                existing.class_name = ind.class_name;
                existing.comment =
                    merge_descriptions(existing.comment.as_deref(), ind.comment.as_deref());
            } else {
                self.individuals.push(ind);
            }
        }
        self.save_session();
    }

    pub fn add_class_mappings(&mut self, new_mappings: Vec<ClassMapping>) {
        for m in new_mappings {
            if let Some(existing) = self
                .class_mappings
                .iter_mut()
                .find(|x| x.term.eq_ignore_ascii_case(&m.term))
            {
                *existing = m;
            } else {
                self.class_mappings.push(m);
            }
        }
        self.save_session();
    }

    pub fn add_property_mappings(&mut self, new_mappings: Vec<PropertyMapping>) {
        for m in new_mappings {
            if let Some(existing) = self
                .property_mappings
                .iter_mut()
                .find(|x| x.property_name.eq_ignore_ascii_case(&m.property_name))
            {
                *existing = m;
            } else {
                self.property_mappings.push(m);
            }
        }
        self.save_session();
    }

    pub fn add_saref_patterns(&mut self, patterns: Vec<String>) {
        for p in patterns {
            if !self
                .saref_patterns
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&p))
            {
                self.saref_patterns.push(p);
            }
        }
        self.save_session();
    }

    pub fn add_restrictions(&mut self, new_restrictions: Vec<PropertyRestrictionDefinition>) {
        for r in new_restrictions {
            let exists = self.restrictions.iter_mut().find(|x| {
                x.class_name.eq_ignore_ascii_case(&r.class_name)
                    && x.property_name.eq_ignore_ascii_case(&r.property_name)
            });
            if let Some(existing) = exists {
                *existing = r;
            } else {
                self.restrictions.push(r);
            }
        }
        self.save_session();
    }
}

pub static STAGED_INVENTORY: LazyLock<Mutex<StagedOntologyInventory>> =
    LazyLock::new(|| Mutex::new(StagedOntologyInventory::load_session()));
