use crate::schema::{
    is_builtin_scalar_type, normalize_xsd_datatype, strip_prefix_or_iri, SchemaClassDef,
    SchemaDataPropertyDef, SchemaEnumMember, SchemaEnumerationDef, SchemaFormat,
    SchemaObjectPropertyDef, SchemaSourceSummary, SupportingSchemaContext,
};
use anyhow::{Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default)]
pub(crate) struct XmlNode {
    pub tag: String,
    pub attrs: BTreeMap<String, String>,
    pub text: String,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn parse(xml: &str) -> Result<XmlNode> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(true);

        let mut stack: Vec<XmlNode> = vec![XmlNode {
            tag: "__root__".to_string(),
            ..Default::default()
        }];

        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) => {
                    let node = Self::from_start(e, &reader)?;
                    stack.push(node);
                }
                Ok(Event::Empty(ref e)) => {
                    let node = Self::from_start(e, &reader)?;
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                }
                Ok(Event::Text(ref e)) => {
                    let decoded = e
                        .unescape()
                        .map_err(|err| anyhow::anyhow!("XML text unescape error: {}", err))?;
                    let trimmed = decoded.trim();
                    if !trimmed.is_empty() {
                        if let Some(curr) = stack.last_mut() {
                            if !curr.text.is_empty() {
                                curr.text.push(' ');
                            }
                            curr.text.push_str(trimmed);
                        }
                    }
                }
                Ok(Event::CData(ref e)) => {
                    let decoded = reader
                        .decoder()
                        .decode(e.as_ref())
                        .map_err(|err| anyhow::anyhow!("XML CDATA decode error: {}", err))?;
                    let trimmed = decoded.trim();
                    if !trimmed.is_empty() {
                        if let Some(curr) = stack.last_mut() {
                            if !curr.text.is_empty() {
                                curr.text.push(' ');
                            }
                            curr.text.push_str(trimmed);
                        }
                    }
                }
                Ok(Event::End(_)) => {
                    if stack.len() > 1 {
                        if let Some(completed) = stack.pop() {
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(completed);
                            }
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(err) => {
                    return Err(anyhow::anyhow!(
                        "XML parse error at position {}: {}",
                        reader.error_position(),
                        err
                    ));
                }
            }
        }

        let mut root_wrapper = stack.pop().unwrap_or_default();
        if root_wrapper.children.len() == 1 {
            Ok(root_wrapper.children.remove(0))
        } else {
            Ok(root_wrapper)
        }
    }

    fn from_start(e: &BytesStart<'_>, reader: &Reader<&[u8]>) -> Result<XmlNode> {
        let qname = e.name();
        let raw_name = reader
            .decoder()
            .decode(qname.as_ref())
            .context("Failed to decode XML tag name")?;
        let local_tag = strip_xml_prefix(&raw_name).to_string();

        let mut attrs = BTreeMap::new();
        for attr_res in e.attributes() {
            let attr = attr_res.map_err(|err| anyhow::anyhow!("Invalid XML attribute: {}", err))?;
            let key_raw = reader
                .decoder()
                .decode(attr.key.as_ref())
                .context("Failed to decode XML attribute key")?;
            let val_cow = attr
                .decode_and_unescape_value(reader.decoder())
                .map_err(|err| anyhow::anyhow!("Failed to decode XML attribute value: {}", err))?;
            attrs.insert(key_raw.into_owned(), val_cow.into_owned());
        }

        Ok(XmlNode {
            tag: local_tag,
            attrs,
            text: String::new(),
            children: Vec::new(),
        })
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        if let Some(v) = self.attrs.get(name) {
            return Some(v.as_str());
        }
        self.attrs
            .iter()
            .find(|(k, _)| strip_xml_prefix(k).eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn strip_xml_prefix(qname: &str) -> &str {
    if let Some(idx) = qname.find(':') {
        &qname[idx + 1..]
    } else {
        qname
    }
}

struct PendingProperty {
    name: String,
    owner_class: String,
    raw_type: String,
    min_card: Option<u32>,
    max_card: Option<u32>,
    pres_cond: Option<String>,
    description: Option<String>,
}

pub fn parse_xsd_str(xml: &str, source_path: &str) -> Result<SupportingSchemaContext> {
    let root = XmlNode::parse(xml)
        .with_context(|| format!("Failed to parse XSD XML in '{}'", source_path))?;

    let schema_node = if root.tag.eq_ignore_ascii_case("schema") {
        &root
    } else if let Some(found) = root
        .children
        .iter()
        .find(|c| c.tag.eq_ignore_ascii_case("schema"))
    {
        found
    } else {
        return Err(anyhow::anyhow!(
            "No <xs:schema> root element found in '{}'",
            source_path
        ));
    };

    let target_ns = schema_node.attr("targetNamespace").map(str::to_string);
    let default_module = derive_module_from_ns_or_path(target_ns.as_deref(), source_path);

    let mut simple_scalar_aliases: BTreeMap<String, String> = BTreeMap::new();
    let mut known_enums: BTreeSet<String> = BTreeSet::new();
    let mut known_classes: BTreeSet<String> = BTreeSet::new();
    let mut top_level_element_types: BTreeMap<String, String> = BTreeMap::new();

    let mut classes: Vec<SchemaClassDef> = Vec::new();
    let mut enumerations: Vec<SchemaEnumerationDef> = Vec::new();
    let mut pending_props: Vec<PendingProperty> = Vec::new();

    // Pass 1: Index simpleType aliases, enumerations, and top-level elements/complexTypes
    for child in &schema_node.children {
        match child.tag.as_str() {
            "simpleType" => {
                if let Some(name) = child.attr("name") {
                    let doc = extract_xsd_doc(child);
                    if let Some((base_type, enum_members)) = inspect_simple_type(child) {
                        if !enum_members.is_empty() {
                            known_enums.insert(name.to_lowercase());
                            enumerations.push(SchemaEnumerationDef {
                                name: name.to_string(),
                                module: Some(default_module.clone()),
                                namespace: target_ns.clone(),
                                description: doc,
                                members: enum_members,
                            });
                        } else if let Some(base) = base_type {
                            simple_scalar_aliases.insert(name.to_lowercase(), base);
                        } else {
                            simple_scalar_aliases
                                .insert(name.to_lowercase(), "xsd:string".to_string());
                        }
                    }
                }
            }
            "complexType" => {
                if let Some(name) = child.attr("name") {
                    known_classes.insert(name.to_lowercase());
                }
            }
            "element" => {
                if let Some(name) = child.attr("name") {
                    if let Some(t) = child.attr("type") {
                        top_level_element_types
                            .insert(name.to_lowercase(), strip_prefix_or_iri(t).to_string());
                    } else if child
                        .children
                        .iter()
                        .any(|c| c.tag.eq_ignore_ascii_case("complexType"))
                    {
                        known_classes.insert(name.to_lowercase());
                    }
                }
            }
            _ => {}
        }
    }

    // Resolve chained simpleType scalar aliases (e.g. Percent -> PerCent -> Int16 -> xs:short)
    let resolved_scalars: BTreeMap<String, String> = simple_scalar_aliases
        .keys()
        .map(|k| {
            let mut curr = k.clone();
            for _ in 0..8 {
                if let Some(next) = simple_scalar_aliases.get(&curr) {
                    let clean_next = strip_prefix_or_iri(next).to_lowercase();
                    if is_builtin_scalar_type(&clean_next) {
                        curr = next.clone();
                        break;
                    } else if simple_scalar_aliases.contains_key(&clean_next) {
                        curr = clean_next;
                    } else {
                        curr = next.clone();
                        break;
                    }
                } else {
                    break;
                }
            }
            (k.clone(), normalize_xsd_datatype(&curr))
        })
        .collect();

    // Pass 2: Extract ComplexTypes (named and anonymous under top-level elements)
    for child in &schema_node.children {
        match child.tag.as_str() {
            "complexType" => {
                if let Some(name) = child.attr("name") {
                    extract_complex_type(
                        child,
                        name,
                        extract_xsd_doc(child),
                        &default_module,
                        target_ns.as_deref(),
                        &mut classes,
                        &mut pending_props,
                        &mut enumerations,
                        &mut known_enums,
                    );
                }
            }
            "element" => {
                if let Some(el_name) = child.attr("name") {
                    let el_doc = extract_xsd_doc(child);
                    if let Some(inline_ct) = child
                        .children
                        .iter()
                        .find(|c| c.tag.eq_ignore_ascii_case("complexType"))
                    {
                        let ct_doc = merge_opt_doc(el_doc, extract_xsd_doc(inline_ct));
                        extract_complex_type(
                            inline_ct,
                            el_name,
                            ct_doc,
                            &default_module,
                            target_ns.as_deref(),
                            &mut classes,
                            &mut pending_props,
                            &mut enumerations,
                            &mut known_enums,
                        );
                    } else if let Some(inline_st) = child
                        .children
                        .iter()
                        .find(|c| c.tag.eq_ignore_ascii_case("simpleType"))
                    {
                        if let Some((_base, members)) = inspect_simple_type(inline_st) {
                            if !members.is_empty() {
                                known_enums.insert(el_name.to_lowercase());
                                enumerations.push(SchemaEnumerationDef {
                                    name: el_name.to_string(),
                                    module: Some(default_module.clone()),
                                    namespace: target_ns.clone(),
                                    description: el_doc,
                                    members,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Pass 3: Classify pending properties into ObjectProperty vs DataProperty
    let mut object_properties = Vec::new();
    let mut data_properties = Vec::new();

    for prop in pending_props {
        let local_target = strip_prefix_or_iri(&prop.raw_type);
        let resolved_target = top_level_element_types
            .get(&local_target.to_lowercase())
            .map(String::as_str)
            .unwrap_or(local_target);
        let lower_target = resolved_target.to_lowercase();

        if known_classes.contains(&lower_target) || known_enums.contains(&lower_target) {
            object_properties.push(SchemaObjectPropertyDef {
                name: prop.name,
                module: Some(default_module.clone()),
                domain: Some(prop.owner_class),
                range: Some(resolved_target.to_string()),
                min_cardinality: prop.min_card,
                max_cardinality: prop.max_card,
                presence_condition: prop.pres_cond,
                functional_constraint: None,
                description: prop.description,
            });
        } else if let Some(mapped_xsd) = resolved_scalars.get(&lower_target) {
            data_properties.push(SchemaDataPropertyDef {
                name: prop.name,
                module: Some(default_module.clone()),
                domain: Some(prop.owner_class),
                xsd_datatype: mapped_xsd.clone(),
                unit: None,
                min_cardinality: prop.min_card,
                max_cardinality: prop.max_card,
                presence_condition: prop.pres_cond,
                functional_constraint: None,
                description: prop.description,
            });
        } else if is_builtin_scalar_type(resolved_target) || resolved_target.is_empty() {
            let xsd_dt = if resolved_target.is_empty() {
                "xsd:string".to_string()
            } else {
                normalize_xsd_datatype(resolved_target)
            };
            data_properties.push(SchemaDataPropertyDef {
                name: prop.name,
                module: Some(default_module.clone()),
                domain: Some(prop.owner_class),
                xsd_datatype: xsd_dt,
                unit: None,
                min_cardinality: prop.min_card,
                max_cardinality: prop.max_card,
                presence_condition: prop.pres_cond,
                functional_constraint: None,
                description: prop.description,
            });
        } else {
            // Unresolved non-scalar QName -> treat as referenced complexType Class
            object_properties.push(SchemaObjectPropertyDef {
                name: prop.name,
                module: Some(default_module.clone()),
                domain: Some(prop.owner_class),
                range: Some(resolved_target.to_string()),
                min_cardinality: prop.min_card,
                max_cardinality: prop.max_card,
                presence_condition: prop.pres_cond,
                functional_constraint: None,
                description: prop.description,
            });
        }
    }

    let summary = SchemaSourceSummary {
        path: source_path.to_string(),
        detected_format: SchemaFormat::Xsd,
        namespace: target_ns,
        class_count: classes.len(),
        object_property_count: object_properties.len(),
        data_property_count: data_properties.len(),
        enum_count: enumerations.len(),
    };

    let mut ctx = SupportingSchemaContext {
        sources: vec![summary],
        modules: Vec::new(),
        classes,
        object_properties,
        data_properties,
        enumerations,
    };
    ctx.rebuild_modules();
    Ok(ctx)
}

#[allow(clippy::too_many_arguments)]
fn extract_complex_type(
    ct_node: &XmlNode,
    class_name: &str,
    doc: Option<String>,
    module: &str,
    target_ns: Option<&str>,
    classes: &mut Vec<SchemaClassDef>,
    pending_props: &mut Vec<PendingProperty>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
    known_enums: &mut BTreeSet<String>,
) {
    let is_abstract = ct_node
        .attr("abstract")
        .map_or(false, |v| v == "true" || v == "1");
    let mut parent_class = None;

    for child in &ct_node.children {
        match child.tag.as_str() {
            "complexContent" | "simpleContent" => {
                for sub in &child.children {
                    if sub.tag == "extension" || sub.tag == "restriction" {
                        if let Some(base) = sub.attr("base") {
                            let base_local = strip_prefix_or_iri(base);
                            if !is_builtin_scalar_type(base_local) {
                                parent_class = Some(base_local.to_string());
                            }
                        }
                        collect_compositor_members(
                            sub,
                            class_name,
                            false,
                            module,
                            target_ns,
                            pending_props,
                            enumerations,
                            known_enums,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    collect_compositor_members(
        ct_node,
        class_name,
        false,
        module,
        target_ns,
        pending_props,
        enumerations,
        known_enums,
    );

    classes.push(SchemaClassDef {
        name: class_name.to_string(),
        module: Some(module.to_string()),
        namespace: target_ns.map(str::to_string),
        parent_class,
        is_abstract,
        description: doc,
        synonyms: Vec::new(),
    });
}

#[allow(clippy::too_many_arguments)]
fn collect_compositor_members(
    container: &XmlNode,
    owner_class: &str,
    in_choice: bool,
    module: &str,
    target_ns: Option<&str>,
    pending_props: &mut Vec<PendingProperty>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
    known_enums: &mut BTreeSet<String>,
) {
    for child in &container.children {
        match child.tag.as_str() {
            "sequence" | "all" => {
                let seq_optional = child.attr("minOccurs") == Some("0");
                collect_compositor_members(
                    child,
                    owner_class,
                    in_choice || seq_optional,
                    module,
                    target_ns,
                    pending_props,
                    enumerations,
                    known_enums,
                );
            }
            "choice" => {
                collect_compositor_members(
                    child,
                    owner_class,
                    true,
                    module,
                    target_ns,
                    pending_props,
                    enumerations,
                    known_enums,
                );
            }
            "element" => {
                let prop_name = child
                    .attr("name")
                    .or_else(|| child.attr("ref").map(strip_prefix_or_iri));
                let Some(p_name) = prop_name else { continue };

                let default_min = if in_choice { 0 } else { 1 };
                let min_card = child
                    .attr("minOccurs")
                    .and_then(|v| v.parse::<u32>().ok())
                    .or(Some(default_min));
                let max_card = match child.attr("maxOccurs") {
                    Some("unbounded") => None,
                    Some(v) => v.parse::<u32>().ok(),
                    None => Some(1),
                };

                let pres_cond = if min_card.unwrap_or(0) >= 1 {
                    Some("M".to_string())
                } else {
                    Some("O".to_string())
                };
                let doc = extract_xsd_doc(child);

                let mut raw_type = child
                    .attr("type")
                    .or_else(|| child.attr("ref"))
                    .unwrap_or("xs:string")
                    .to_string();

                if let Some(inline_st) = child
                    .children
                    .iter()
                    .find(|c| c.tag.eq_ignore_ascii_case("simpleType"))
                {
                    if let Some((base, members)) = inspect_simple_type(inline_st) {
                        if !members.is_empty() {
                            let synth_enum_name = format!("{}_{}Kind", owner_class, p_name);
                            known_enums.insert(synth_enum_name.to_lowercase());
                            enumerations.push(SchemaEnumerationDef {
                                name: synth_enum_name.clone(),
                                module: Some(module.to_string()),
                                namespace: target_ns.map(str::to_string),
                                description: doc.clone(),
                                members,
                            });
                            raw_type = synth_enum_name;
                        } else if let Some(b) = base {
                            raw_type = b;
                        }
                    }
                }

                pending_props.push(PendingProperty {
                    name: p_name.to_string(),
                    owner_class: owner_class.to_string(),
                    raw_type,
                    min_card,
                    max_card,
                    pres_cond,
                    description: doc,
                });
            }
            "attribute" => {
                let Some(attr_name) = child
                    .attr("name")
                    .or_else(|| child.attr("ref").map(strip_prefix_or_iri))
                else {
                    continue;
                };
                let required = child
                    .attr("use")
                    .map_or(false, |u| u.eq_ignore_ascii_case("required"));
                let min_card = if required { Some(1) } else { Some(0) };
                let pres_cond = if required {
                    Some("M".to_string())
                } else {
                    Some("O".to_string())
                };
                let raw_type = child.attr("type").unwrap_or("xs:string").to_string();
                let doc = extract_xsd_doc(child);

                pending_props.push(PendingProperty {
                    name: attr_name.to_string(),
                    owner_class: owner_class.to_string(),
                    raw_type,
                    min_card,
                    max_card: Some(1),
                    pres_cond,
                    description: doc,
                });
            }
            _ => {}
        }
    }
}

fn inspect_simple_type(st_node: &XmlNode) -> Option<(Option<String>, Vec<SchemaEnumMember>)> {
    let mut base_type = None;
    let mut members = Vec::new();

    for child in &st_node.children {
        if child.tag == "restriction" {
            base_type = child.attr("base").map(str::to_string);
            for facet in &child.children {
                if facet.tag == "enumeration" {
                    if let Some(val) = facet.attr("value") {
                        members.push(SchemaEnumMember {
                            name: val.to_string(),
                            ordinal: None,
                            description: extract_xsd_doc(facet),
                        });
                    }
                }
            }
        } else if child.tag == "list" {
            base_type = child.attr("itemType").map(str::to_string);
        }
    }

    Some((base_type, members))
}

fn extract_xsd_doc(node: &XmlNode) -> Option<String> {
    let mut parts = Vec::new();
    for child in &node.children {
        if child.tag == "annotation" {
            for doc in &child.children {
                if doc.tag == "documentation" && !doc.text.trim().is_empty() {
                    parts.push(doc.text.trim().to_string());
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn merge_opt_doc(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{} | {}", x, y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn derive_module_from_ns_or_path(ns: Option<&str>, path: &str) -> String {
    if let Some(p) = std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
    {
        if !p.is_empty() {
            return p.to_string();
        }
    }
    if let Some(n) = ns {
        if let Some(seg) = n
            .trim_end_matches(&['/', '#'][..])
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
        {
            return seg.to_string();
        }
    }
    "xsd".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_ieee_2030_5_style_xsd() {
        let xsd = r#"<?xml version="1.0" encoding="UTF-8"?>
        <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"
                   targetNamespace="urn:ieee:std:2030.5:ns"
                   xmlns="urn:ieee:std:2030.5:ns">
            <xs:simpleType name="PerCent">
                <xs:annotation><xs:documentation>Hundredths of a percent (0-10000).</xs:documentation></xs:annotation>
                <xs:restriction base="xs:unsignedShort"/>
            </xs:simpleType>

            <xs:simpleType name="DERControlMode">
                <xs:annotation><xs:documentation>Operational mode for DER inverter control.</xs:documentation></xs:annotation>
                <xs:restriction base="xs:string">
                    <xs:enumeration value="chargeMode">
                        <xs:annotation><xs:documentation>Directs storage to charge.</xs:documentation></xs:annotation>
                    </xs:enumeration>
                    <xs:enumeration value="dischargeMode"/>
                </xs:restriction>
            </xs:simpleType>

            <xs:complexType name="IdentifiedObject" abstract="true">
                <xs:annotation><xs:documentation>Root resource with mRID and description.</xs:documentation></xs:annotation>
                <xs:sequence>
                    <xs:element name="mRID" type="xs:hexBinary" minOccurs="1" maxOccurs="1"/>
                    <xs:element name="description" type="xs:string" minOccurs="0"/>
                </xs:sequence>
            </xs:complexType>

            <xs:complexType name="DERControlBase">
                <xs:sequence>
                    <xs:element name="opModMaxLimW" type="PerCent" minOccurs="0"/>
                    <xs:element name="controlMode" type="DERControlMode" minOccurs="1"/>
                </xs:sequence>
            </xs:complexType>

            <xs:complexType name="DERControl">
                <xs:annotation><xs:documentation>Distributed Energy Resource time-bound control event.</xs:documentation></xs:annotation>
                <xs:complexContent>
                    <xs:extension base="IdentifiedObject">
                        <xs:sequence>
                            <xs:element name="DERControlBase" type="DERControlBase" minOccurs="1"/>
                        </xs:sequence>
                        <xs:attribute name="replyTo" type="xs:anyURI" use="optional"/>
                    </xs:extension>
                </xs:complexContent>
            </xs:complexType>
        </xs:schema>"#;

        let ctx = parse_xsd_str(xsd, "sep.xsd").unwrap();
        assert_eq!(ctx.classes.len(), 3);
        assert_eq!(ctx.enumerations.len(), 1);

        let der_ctrl = ctx.find_class("DERControl").unwrap();
        assert_eq!(der_ctrl.parent_class.as_deref(), Some("IdentifiedObject"));
        assert!(der_ctrl
            .description
            .as_deref()
            .unwrap_or("")
            .contains("Distributed Energy Resource"));

        let max_lim = ctx.find_data_property("opModMaxLimW").unwrap();
        assert_eq!(max_lim.xsd_datatype, "xsd:unsignedShort");

        let ctrl_mode = ctx.find_object_property("controlMode").unwrap();
        assert_eq!(ctrl_mode.range.as_deref(), Some("DERControlMode"));
        assert_eq!(ctrl_mode.min_cardinality, Some(1));

        let defs = ctx.to_ontology_definitions();
        assert!(defs.individuals.len() >= 2);
        assert!(!defs.restrictions.is_empty());
    }
}
