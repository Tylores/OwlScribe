use crate::schema::xsd::XmlNode;
use crate::schema::{
    is_builtin_scalar_type, normalize_xsd_datatype, SchemaClassDef, SchemaDataPropertyDef,
    SchemaEnumMember, SchemaEnumerationDef, SchemaFormat, SchemaObjectPropertyDef,
    SchemaSourceSummary, SupportingSchemaContext,
};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Parses one or more IEC 61850 Namespace Definition (`.nsd`) XML sources, resolving
/// cross-file `<Doc id="...">` descriptions (e.g. companion `.nsd` translation files) in Pass 1
/// before building LNClass, CDC, DataObject, DataAttribute, and Enumeration models in Pass 2.
pub fn parse_nsd_sources(sources: &[(&str, &str)]) -> Result<SupportingSchemaContext> {
    let mut parsed_trees: Vec<(String, XmlNode)> = Vec::with_capacity(sources.len());
    let mut doc_table: BTreeMap<String, String> = BTreeMap::new();
    let mut known_enums: BTreeSet<String> = BTreeSet::new();
    let mut known_classes: BTreeSet<String> = BTreeSet::new();

    // Pass 1: Parse XML trees, collect all <Doc id="..."> entries, and index Enumeration & Class names
    for (path, xml) in sources {
        let root = XmlNode::parse(xml)
            .with_context(|| format!("Failed to parse IEC 61850 NSD XML in '{}'", path))?;
        collect_docs_and_types(&root, &mut doc_table, &mut known_enums, &mut known_classes);
        parsed_trees.push(((*path).to_string(), root));
    }

    let mut combined = SupportingSchemaContext::default();

    // Pass 2: Extract LNClasses, CDCs, ConstructedAttributes, DataObjects, DataAttributes, Enumerations
    for (path, root) in &parsed_trees {
        let ns_id = find_ns_id(root);
        let fallback_mod = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("iec61850")
            .to_string();

        let mut classes = Vec::new();
        let mut object_properties = Vec::new();
        let mut data_properties = Vec::new();
        let mut enumerations = Vec::new();

        extract_nsd_entities(
            root,
            ns_id.as_deref(),
            &fallback_mod,
            &doc_table,
            &known_enums,
            &known_classes,
            &mut classes,
            &mut object_properties,
            &mut data_properties,
            &mut enumerations,
        );

        let summary = SchemaSourceSummary {
            path: path.clone(),
            detected_format: SchemaFormat::Nsd,
            namespace: ns_id,
            class_count: classes.len(),
            object_property_count: object_properties.len(),
            data_property_count: data_properties.len(),
            enum_count: enumerations.len(),
        };

        let file_ctx = SupportingSchemaContext {
            sources: vec![summary],
            modules: Vec::new(),
            classes,
            object_properties,
            data_properties,
            enumerations,
        };
        combined.merge(file_ctx);
    }

    combined.rebuild_modules();
    Ok(combined)
}

pub fn parse_nsd_str(xml: &str, source_path: &str) -> Result<SupportingSchemaContext> {
    parse_nsd_sources(&[(source_path, xml)])
}

fn collect_docs_and_types(
    node: &XmlNode,
    doc_table: &mut BTreeMap<String, String>,
    known_enums: &mut BTreeSet<String>,
    known_classes: &mut BTreeSet<String>,
) {
    match node.tag.as_str() {
        "Doc" => {
            if let Some(id) = node.attr("id") {
                if !node.text.trim().is_empty() {
                    doc_table.insert(id.to_string(), node.text.trim().to_string());
                }
            }
        }
        "Enumeration" | "EnumType" => {
            if let Some(name) = node.attr("name").or_else(|| node.attr("id")) {
                known_enums.insert(name.to_lowercase());
            }
        }
        "LNClass" | "AbstractLNClass" | "CDC" | "ConstructedAttribute" | "DAType" => {
            if let Some(name) = node.attr("name").or_else(|| node.attr("id")) {
                known_classes.insert(name.to_lowercase());
            }
        }
        _ => {}
    }

    for child in &node.children {
        collect_docs_and_types(child, doc_table, known_enums, known_classes);
    }
}

fn find_ns_id(root: &XmlNode) -> Option<String> {
    if root.tag == "NS" || root.tag == "NSD" {
        if let Some(id) = root.attr("id").or_else(|| root.attr("xmlns")) {
            return Some(id.to_string());
        }
    }
    for child in &root.children {
        if let Some(found) = find_ns_id(child) {
            return Some(found);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn extract_nsd_entities(
    node: &XmlNode,
    ns_id: Option<&str>,
    fallback_mod: &str,
    doc_table: &BTreeMap<String, String>,
    known_enums: &BTreeSet<String>,
    known_classes: &BTreeSet<String>,
    classes: &mut Vec<SchemaClassDef>,
    object_properties: &mut Vec<SchemaObjectPropertyDef>,
    data_properties: &mut Vec<SchemaDataPropertyDef>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
) {
    match node.tag.as_str() {
        "LNClass" | "AbstractLNClass" => {
            if let Some(name) = node.attr("name") {
                let is_abstract = node.tag == "AbstractLNClass"
                    || node
                        .attr("isAbstract")
                        .map_or(false, |v| v == "true" || v == "1");
                let parent = node.attr("base").map(str::to_string);
                let title = resolve_doc_attr(node, "titleID", doc_table);
                let desc = merge_title_and_desc(
                    title.as_deref(),
                    resolve_node_description(node, doc_table).as_deref(),
                );
                let mut synonyms = Vec::new();
                if let Some(t) = title {
                    if !t.eq_ignore_ascii_case(name) {
                        synonyms.push(t);
                    }
                }

                // Group Logical Nodes by their IEC 61850 1-letter or 3-letter prefix (e.g. MMXU -> LN_M, DER -> LN_D)
                let ln_module = if let Some(grp) = node.attr("group") {
                    format!("LN_{}", grp)
                } else if name.len() == 4 && name.chars().all(|c| c.is_ascii_uppercase()) {
                    format!("LN_{}", &name[..1])
                } else {
                    fallback_mod.to_string()
                };

                classes.push(SchemaClassDef {
                    name: name.to_string(),
                    module: Some(ln_module.clone()),
                    namespace: ns_id.map(str::to_string),
                    parent_class: parent,
                    is_abstract,
                    description: desc,
                    synonyms,
                });

                extract_member_elements(
                    node,
                    name,
                    &ln_module,
                    doc_table,
                    known_enums,
                    known_classes,
                    object_properties,
                    data_properties,
                );
            }
            return;
        }
        "CDC" | "ConstructedAttribute" | "DAType" => {
            if let Some(name) = node.attr("name").or_else(|| node.attr("id")) {
                let is_abstract = node
                    .attr("isAbstract")
                    .map_or(false, |v| v == "true" || v == "1");
                let parent = node.attr("base").map(str::to_string);
                let title = resolve_doc_attr(node, "titleID", doc_table);
                let desc = merge_title_and_desc(
                    title.as_deref(),
                    resolve_node_description(node, doc_table).as_deref(),
                );
                let mut synonyms = Vec::new();
                if let Some(t) = title {
                    if !t.eq_ignore_ascii_case(name) {
                        synonyms.push(t);
                    }
                }

                let mod_name = if node.tag == "CDC" {
                    "CDC".to_string()
                } else {
                    "ConstructedAttribute".to_string()
                };

                classes.push(SchemaClassDef {
                    name: name.to_string(),
                    module: Some(mod_name.clone()),
                    namespace: ns_id.map(str::to_string),
                    parent_class: parent,
                    is_abstract,
                    description: desc,
                    synonyms,
                });

                extract_member_elements(
                    node,
                    name,
                    &mod_name,
                    doc_table,
                    known_enums,
                    known_classes,
                    object_properties,
                    data_properties,
                );
            }
            return;
        }
        "Enumeration" | "EnumType" => {
            if let Some(name) = node.attr("name").or_else(|| node.attr("id")) {
                let desc = resolve_node_description(node, doc_table);
                let mut members = Vec::new();

                for child in &node.children {
                    if child.tag == "Literal" || child.tag == "EnumVal" {
                        let lit_name = child
                            .attr("name")
                            .map(str::to_string)
                            .or_else(|| {
                                if !child.text.trim().is_empty() {
                                    Some(child.text.trim().to_string())
                                } else {
                                    None
                                }
                            });
                        if let Some(m_name) = lit_name {
                            if !m_name.is_empty() {
                                let ord = child
                                    .attr("literalVal")
                                    .or_else(|| child.attr("ord"))
                                    .map(str::to_string);
                                let m_desc = resolve_node_description(child, doc_table);
                                members.push(SchemaEnumMember {
                                    name: m_name,
                                    ordinal: ord,
                                    description: m_desc,
                                });
                            }
                        }
                    }
                }

                enumerations.push(SchemaEnumerationDef {
                    name: name.to_string(),
                    module: Some("Enumeration".to_string()),
                    namespace: ns_id.map(str::to_string),
                    description: desc,
                    members,
                });
            }
            return;
        }
        _ => {}
    }

    for child in &node.children {
        extract_nsd_entities(
            child,
            ns_id,
            fallback_mod,
            doc_table,
            known_enums,
            known_classes,
            classes,
            object_properties,
            data_properties,
            enumerations,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_member_elements(
    owner_node: &XmlNode,
    owner_class: &str,
    module: &str,
    doc_table: &BTreeMap<String, String>,
    known_enums: &BTreeSet<String>,
    known_classes: &BTreeSet<String>,
    object_properties: &mut Vec<SchemaObjectPropertyDef>,
    data_properties: &mut Vec<SchemaDataPropertyDef>,
) {
    for child in &owner_node.children {
        match child.tag.as_str() {
            "DataObject" | "SubDataObject" => {
                let Some(do_name) = child.attr("name") else {
                    continue;
                };
                let target_cdc = child.attr("type").unwrap_or("CDC").to_string();
                let pres = child.attr("presCond").map(str::to_string);
                let (min_c, max_c) = parse_nsd_presence_cardinality(pres.as_deref());
                let desc = resolve_node_description(child, doc_table);

                object_properties.push(SchemaObjectPropertyDef {
                    name: do_name.to_string(),
                    module: Some(module.to_string()),
                    domain: Some(owner_class.to_string()),
                    range: Some(target_cdc),
                    min_cardinality: min_c,
                    max_cardinality: max_c,
                    presence_condition: pres,
                    functional_constraint: None,
                    description: desc,
                });
            }
            "DataAttribute" | "SubDataAttribute" | "BDA" | "ServiceDataAttribute" => {
                let Some(da_name) = child.attr("name") else {
                    continue;
                };
                let raw_type = child
                    .attr("type")
                    .or_else(|| child.attr("bType"))
                    .unwrap_or("VisString255");
                let type_kind = child.attr("typeKind").unwrap_or("");
                let fc = child.attr("fc").map(str::to_string);
                let pres = child.attr("presCond").map(str::to_string);
                let (min_c, max_c) = parse_nsd_presence_cardinality(pres.as_deref());
                let desc = resolve_node_description(child, doc_table);

                let is_enum_or_struct = type_kind.eq_ignore_ascii_case("ENUMERATED")
                    || type_kind.eq_ignore_ascii_case("CONSTRUCTED")
                    || type_kind.eq_ignore_ascii_case("Struct")
                    || type_kind.eq_ignore_ascii_case("Enum")
                    || known_enums.contains(&raw_type.to_lowercase())
                    || known_classes.contains(&raw_type.to_lowercase());

                if is_enum_or_struct && !is_builtin_scalar_type(raw_type) {
                    let target_type = child.attr("type").unwrap_or(raw_type).to_string();
                    object_properties.push(SchemaObjectPropertyDef {
                        name: da_name.to_string(),
                        module: Some(module.to_string()),
                        domain: Some(owner_class.to_string()),
                        range: Some(target_type),
                        min_cardinality: min_c,
                        max_cardinality: max_c,
                        presence_condition: pres,
                        functional_constraint: fc,
                        description: desc,
                    });
                } else {
                    data_properties.push(SchemaDataPropertyDef {
                        name: da_name.to_string(),
                        module: Some(module.to_string()),
                        domain: Some(owner_class.to_string()),
                        xsd_datatype: normalize_xsd_datatype(raw_type),
                        unit: None,
                        min_cardinality: min_c,
                        max_cardinality: max_c,
                        presence_condition: pres,
                        functional_constraint: fc,
                        description: desc,
                    });
                }
            }
            _ => {}
        }
    }
}

fn parse_nsd_presence_cardinality(pres_cond: Option<&str>) -> (Option<u32>, Option<u32>) {
    let Some(pc) = pres_cond else {
        return (None, None);
    };
    match pc {
        "M" => (Some(1), Some(1)),
        "Mmulti" => (Some(1), None),
        "O" | "AtLeastOne" => (Some(0), Some(1)),
        "Omulti" => (Some(0), None),
        _ if pc.starts_with('M') => (Some(1), None),
        _ => (Some(0), None),
    }
}

fn resolve_doc_attr(
    node: &XmlNode,
    attr_name: &str,
    doc_table: &BTreeMap<String, String>,
) -> Option<String> {
    node.attr(attr_name)
        .and_then(|id| doc_table.get(id).cloned())
}

fn resolve_node_description(
    node: &XmlNode,
    doc_table: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(desc_id) = node.attr("descID") {
        if let Some(resolved) = doc_table.get(desc_id) {
            return Some(resolved.clone());
        }
    }
    if let Some(inline_desc) = node.attr("desc") {
        if !inline_desc.trim().is_empty() {
            return Some(inline_desc.trim().to_string());
        }
    }
    for child in &node.children {
        if child.tag == "Doc" && !child.text.trim().is_empty() {
            return Some(child.text.trim().to_string());
        }
    }
    None
}

fn merge_title_and_desc(title: Option<&str>, desc: Option<&str>) -> Option<String> {
    match (title, desc) {
        (Some(t), Some(d)) if !t.is_empty() && !d.is_empty() => {
            if d.to_lowercase().contains(&t.to_lowercase()) {
                Some(d.to_string())
            } else {
                Some(format!("{}: {}", t, d))
            }
        }
        (Some(t), _) if !t.is_empty() => Some(t.to_string()),
        (_, Some(d)) if !d.is_empty() => Some(d.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::SupportingSchemaFilter;

    #[test]
    fn test_parse_iec_61850_nsd_with_companion_docs_and_filtering() {
        let nsd_7_3 = r#"<?xml version="1.0" encoding="UTF-8"?>
        <NS id="IEC 61850-7-3" version="2007" revision="B">
            <Enumerations>
                <Enumeration name="BehaviourModeKind" descID="Doc_BehKind">
                    <Literal name="on" literalVal="1" descID="Doc_Beh_On"/>
                    <Literal name="blocked" literalVal="2"/>
                    <Literal name="off" literalVal="5"/>
                </Enumeration>
            </Enumerations>
            <ConstructedAttributes>
                <ConstructedAttribute name="AnalogueValue" descID="Doc_AV">
                    <SubDataAttribute name="f" type="FLOAT32" typeKind="BASIC" presCond="O"/>
                </ConstructedAttribute>
            </ConstructedAttributes>
            <CDCs>
                <CDC name="MV" descID="Doc_MV">
                    <DataAttribute name="mag" type="AnalogueValue" typeKind="CONSTRUCTED" fc="MX" presCond="M" descID="Doc_mag"/>
                    <DataAttribute name="q" type="Quality" typeKind="BASIC" fc="MX" presCond="M"/>
                    <DataAttribute name="t" type="Timestamp" typeKind="BASIC" fc="MX" presCond="M"/>
                </CDC>
                <CDC name="ENS">
                    <DataAttribute name="stVal" type="BehaviourModeKind" typeKind="ENUMERATED" fc="ST" presCond="M"/>
                </CDC>
            </CDCs>
        </NS>"#;

        let nsd_7_4 = r#"<?xml version="1.0" encoding="UTF-8"?>
        <NS id="IEC 61850-7-4" version="2007" revision="B">
            <LNClasses>
                <AbstractLNClass name="DomainLN" isAbstract="true" descID="Doc_DomainLN">
                    <DataObject name="Beh" type="ENS" presCond="M"/>
                </AbstractLNClass>
                <LNClass name="MMXU" base="DomainLN" group="M" titleID="Title_MMXU" descID="Doc_MMXU">
                    <DataObject name="TotW" type="MV" presCond="M" descID="Doc_TotW"/>
                    <DataObject name="Hz" type="MV" presCond="O"/>
                </LNClass>
                <LNClass name="XCBR" base="DomainLN" group="X" desc="Circuit breaker">
                    <DataObject name="Loc" type="ENS" presCond="M"/>
                </LNClass>
            </LNClasses>
        </NS>"#;

        let nsd_en_docs = r#"<?xml version="1.0" encoding="UTF-8"?>
        <Translation lang="en">
            <Docs>
                <Doc id="Title_MMXU">Measurement</Doc>
                <Doc id="Doc_MMXU">Logical node for three-phase electrical operational measurements.</Doc>
                <Doc id="Doc_TotW">Total active power across phases.</Doc>
                <Doc id="Doc_MV">Measured value common data class.</Doc>
                <Doc id="Doc_mag">Deadbanded magnitude of a measured value.</Doc>
                <Doc id="Doc_AV">Floating point or integer analogue representation.</Doc>
                <Doc id="Doc_BehKind">Logical node operational behaviour state.</Doc>
                <Doc id="Doc_Beh_On">Normal enabled state.</Doc>
                <Doc id="Doc_DomainLN">Base abstract logical node.</Doc>
            </Docs>
        </Translation>"#;

        let ctx = parse_nsd_sources(&[
            ("7-3.nsd", nsd_7_3),
            ("7-4.nsd", nsd_7_4),
            ("en-docs.nsd", nsd_en_docs),
        ])
        .unwrap();

        let mmxu = ctx.find_class("MMXU").unwrap();
        assert_eq!(mmxu.parent_class.as_deref(), Some("DomainLN"));
        assert_eq!(mmxu.module.as_deref(), Some("LN_M"));
        assert!(mmxu.synonyms.iter().any(|s| s == "Measurement"));
        assert!(mmxu
            .description
            .as_deref()
            .unwrap_or("")
            .contains("operational measurements"));

        // Match by synonym "Measurement"
        assert_eq!(ctx.find_class("Measurement").unwrap().name, "MMXU");

        // Verify transitive filtering: selecting LN_M pulls in MMXU, parent DomainLN, CDCs MV & ENS, ConstructedAttribute AnalogueValue, and Enum BehaviourModeKind, while excluding XCBR!
        let filtered = ctx.filtered(&SupportingSchemaFilter {
            modules: Some(vec!["LN_M".to_string()]),
            ..Default::default()
        });
        assert!(filtered.find_class("MMXU").is_some());
        assert!(filtered.find_class("DomainLN").is_some());
        assert!(filtered.find_class("MV").is_some());
        assert!(filtered.find_class("AnalogueValue").is_some());
        assert!(filtered.find_enum("BehaviourModeKind").is_some());
        assert!(filtered.find_class("XCBR").is_none());

        let defs = filtered.to_ontology_definitions();
        assert!(defs
            .restrictions
            .iter()
            .any(|r| r.class_name == "MMXU" && r.property_name == "TotW" && r.min_cardinality == Some(1)));
    }
}
