use crate::schema::{
    normalize_xsd_datatype, SchemaClassDef, SchemaDataPropertyDef, SchemaEnumMember,
    SchemaEnumerationDef, SchemaFormat, SchemaObjectPropertyDef, SchemaSourceSummary,
    SupportingSchemaContext,
};
use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub fn parse_json_schema_str(json_str: &str, source_path: &str) -> Result<SupportingSchemaContext> {
    let root: Value = serde_json::from_str(json_str)
        .with_context(|| format!("Failed to parse JSON Schema in '{}'", source_path))?;
    let Some(root_obj) = root.as_object() else {
        return Err(anyhow::anyhow!(
            "JSON Schema root must be a JSON object in '{}'",
            source_path
        ));
    };

    let schema_id = root_obj
        .get("$id")
        .or_else(|| root_obj.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let default_mod = std::path::Path::new(source_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("json_schema")
        .to_string();

    let mut classes = Vec::new();
    let mut object_properties = Vec::new();
    let mut data_properties = Vec::new();
    let mut enumerations = Vec::new();
    let mut known_enums = BTreeSet::new();
    let mut scalar_defs: std::collections::BTreeMap<String, (String, Option<String>)> =
        std::collections::BTreeMap::new();

    // Collect definition maps ($defs, definitions, OpenAPI components.schemas)
    let mut def_entries: Vec<(String, &Map<String, Value>)> = Vec::new();
    for key in ["$defs", "definitions"] {
        if let Some(defs_map) = root_obj.get(key).and_then(Value::as_object) {
            for (name, val) in defs_map {
                if let Some(obj) = val.as_object() {
                    def_entries.push((name.clone(), obj));
                }
            }
        }
    }
    if let Some(comp_schemas) = root_obj
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
    {
        for (name, val) in comp_schemas {
            if let Some(obj) = val.as_object() {
                def_entries.push((name.clone(), obj));
            }
        }
    }

    // Also include root object if it defines properties directly
    if root_obj.contains_key("properties") || root_obj.contains_key("allOf") {
        let root_name = root_obj
            .get("title")
            .and_then(Value::as_str)
            .map(sanitize_schema_title)
            .unwrap_or_else(|| default_mod.clone());
        def_entries.push((root_name, root_obj));
    }

    // Pass 1: Identify enumerations and scalar aliases in $defs
    for (name, obj) in &def_entries {
        if let Some(enum_arr) = obj.get("enum").and_then(Value::as_array) {
            let members = extract_json_enum_members(enum_arr);
            if !members.is_empty() {
                known_enums.insert(name.to_lowercase());
                enumerations.push(SchemaEnumerationDef {
                    name: name.clone(),
                    module: Some(default_mod.clone()),
                    namespace: schema_id.clone(),
                    description: json_desc(obj),
                    members,
                });
                continue;
            }
        }

        let is_obj = obj.get("type").and_then(Value::as_str) == Some("object")
            || obj.contains_key("properties")
            || obj.contains_key("allOf");
        if !is_obj {
            if let Some(t) = obj.get("type").and_then(Value::as_str) {
                let dt = map_json_scalar_type(t, obj.get("format").and_then(Value::as_str));
                let unit = extract_json_unit(obj);
                scalar_defs.insert(name.to_lowercase(), (dt, unit));
            }
        }
    }

    // Pass 2: Extract object schemas, allOf inheritance, and properties
    for (name, obj) in &def_entries {
        if known_enums.contains(&name.to_lowercase()) || scalar_defs.contains_key(&name.to_lowercase())
        {
            continue;
        }

        let mut parent_class: Option<String> = None;
        let mut required_set: BTreeSet<String> = collect_required_fields(obj);
        let mut merged_props: Vec<(String, &Map<String, Value>)> = Vec::new();

        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            for (p_name, p_val) in props {
                if let Some(p_obj) = p_val.as_object() {
                    merged_props.push((p_name.clone(), p_obj));
                }
            }
        }

        if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
            for sub in all_of {
                if let Some(sub_obj) = sub.as_object() {
                    if let Some(r) = sub_obj.get("$ref").and_then(Value::as_str) {
                        if parent_class.is_none() {
                            parent_class = Some(extract_ref_name(r).to_string());
                        }
                    }
                    for req in collect_required_fields(sub_obj) {
                        required_set.insert(req);
                    }
                    if let Some(props) = sub_obj.get("properties").and_then(Value::as_object) {
                        for (p_name, p_val) in props {
                            if let Some(p_obj) = p_val.as_object() {
                                merged_props.push((p_name.clone(), p_obj));
                            }
                        }
                    }
                }
            }
        }

        let mut synonyms = Vec::new();
        if let Some(title) = obj.get("title").and_then(Value::as_str) {
            if !title.eq_ignore_ascii_case(name) && !title.trim().is_empty() {
                synonyms.push(title.trim().to_string());
            }
        }

        classes.push(SchemaClassDef {
            name: name.clone(),
            module: Some(default_mod.clone()),
            namespace: schema_id.clone(),
            parent_class,
            is_abstract: false,
            description: json_desc(obj),
            synonyms,
        });

        for (p_name, p_obj) in merged_props {
            let is_req = required_set.contains(&p_name);
            let min_card = if is_req { Some(1) } else { Some(0) };
            let pres_cond = if is_req {
                Some("M".to_string())
            } else {
                Some("O".to_string())
            };
            let p_desc = json_desc(p_obj);

            if let Some(r) = p_obj.get("$ref").and_then(Value::as_str) {
                let target = extract_ref_name(r);
                if let Some((dt, ref_unit)) = scalar_defs.get(&target.to_lowercase()) {
                    data_properties.push(SchemaDataPropertyDef {
                        name: p_name,
                        module: Some(default_mod.clone()),
                        domain: Some(name.clone()),
                        xsd_datatype: dt.clone(),
                        unit: extract_json_unit(p_obj).or_else(|| ref_unit.clone()),
                        min_cardinality: min_card,
                        max_cardinality: Some(1),
                        presence_condition: pres_cond,
                        functional_constraint: None,
                        description: p_desc,
                    });
                } else {
                    object_properties.push(SchemaObjectPropertyDef {
                        name: p_name,
                        module: Some(default_mod.clone()),
                        domain: Some(name.clone()),
                        range: Some(target.to_string()),
                        min_cardinality: min_card,
                        max_cardinality: Some(1),
                        presence_condition: pres_cond,
                        functional_constraint: None,
                        description: p_desc,
                    });
                }
                continue;
            }

            if let Some(enum_arr) = p_obj.get("enum").and_then(Value::as_array) {
                let members = extract_json_enum_members(enum_arr);
                if !members.is_empty() {
                    let enum_name = format!("{}_{}Enum", name, p_name);
                    known_enums.insert(enum_name.to_lowercase());
                    enumerations.push(SchemaEnumerationDef {
                        name: enum_name.clone(),
                        module: Some(default_mod.clone()),
                        namespace: schema_id.clone(),
                        description: p_desc.clone(),
                        members,
                    });
                    object_properties.push(SchemaObjectPropertyDef {
                        name: p_name,
                        module: Some(default_mod.clone()),
                        domain: Some(name.clone()),
                        range: Some(enum_name),
                        min_cardinality: min_card,
                        max_cardinality: Some(1),
                        presence_condition: pres_cond,
                        functional_constraint: None,
                        description: p_desc,
                    });
                    continue;
                }
            }

            let p_type = extract_json_type_str(p_obj).unwrap_or("string");
            if p_type == "array" {
                if let Some(items_obj) = p_obj.get("items").and_then(Value::as_object) {
                    let min_items = p_obj
                        .get("minItems")
                        .and_then(Value::as_u64)
                        .map(|n| n as u32)
                        .or(min_card);
                    let max_items = p_obj
                        .get("maxItems")
                        .and_then(Value::as_u64)
                        .map(|n| n as u32);
                    if let Some(item_ref) = items_obj.get("$ref").and_then(Value::as_str) {
                        let target = extract_ref_name(item_ref);
                        object_properties.push(SchemaObjectPropertyDef {
                            name: p_name,
                            module: Some(default_mod.clone()),
                            domain: Some(name.clone()),
                            range: Some(target.to_string()),
                            min_cardinality: min_items,
                            max_cardinality: max_items,
                            presence_condition: pres_cond,
                            functional_constraint: None,
                            description: p_desc,
                        });
                    } else {
                        let item_t = extract_json_type_str(items_obj).unwrap_or("string");
                        let dt = map_json_scalar_type(
                            item_t,
                            items_obj.get("format").and_then(Value::as_str),
                        );
                        data_properties.push(SchemaDataPropertyDef {
                            name: p_name,
                            module: Some(default_mod.clone()),
                            domain: Some(name.clone()),
                            xsd_datatype: dt,
                            unit: extract_json_unit(p_obj).or_else(|| extract_json_unit(items_obj)),
                            min_cardinality: min_items,
                            max_cardinality: max_items,
                            presence_condition: pres_cond,
                            functional_constraint: None,
                            description: p_desc,
                        });
                    }
                }
            } else if p_type == "object" && p_obj.contains_key("properties") {
                let inline_cls = format!("{}_{}", name, capitalize_first(&p_name));
                classes.push(SchemaClassDef {
                    name: inline_cls.clone(),
                    module: Some(default_mod.clone()),
                    namespace: schema_id.clone(),
                    parent_class: None,
                    is_abstract: false,
                    description: p_desc.clone(),
                    synonyms: Vec::new(),
                });
                object_properties.push(SchemaObjectPropertyDef {
                    name: p_name,
                    module: Some(default_mod.clone()),
                    domain: Some(name.clone()),
                    range: Some(inline_cls),
                    min_cardinality: min_card,
                    max_cardinality: Some(1),
                    presence_condition: pres_cond,
                    functional_constraint: None,
                    description: p_desc,
                });
            } else {
                let dt =
                    map_json_scalar_type(p_type, p_obj.get("format").and_then(Value::as_str));
                data_properties.push(SchemaDataPropertyDef {
                    name: p_name,
                    module: Some(default_mod.clone()),
                    domain: Some(name.clone()),
                    xsd_datatype: dt,
                    unit: extract_json_unit(p_obj),
                    min_cardinality: min_card,
                    max_cardinality: Some(1),
                    presence_condition: pres_cond,
                    functional_constraint: None,
                    description: p_desc,
                });
            }
        }
    }

    let summary = SchemaSourceSummary {
        path: source_path.to_string(),
        detected_format: SchemaFormat::JsonSchema,
        namespace: schema_id,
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

fn collect_required_fields(obj: &Map<String, Value>) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Some(arr) = obj.get("required").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                set.insert(s.to_string());
            }
        }
    }
    set
}

fn extract_json_enum_members(arr: &[Value]) -> Vec<SchemaEnumMember> {
    arr.iter()
        .filter_map(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(SchemaEnumMember {
                name: s.trim().to_string(),
                ordinal: None,
                description: None,
            }),
            Value::Number(n) => Some(SchemaEnumMember {
                name: format!("val_{}", n),
                ordinal: Some(n.to_string()),
                description: None,
            }),
            _ => None,
        })
        .collect()
}

fn extract_ref_name(ref_str: &str) -> &str {
    if let Some(pos) = ref_str.rfind('/') {
        &ref_str[pos + 1..]
    } else if let Some(pos) = ref_str.rfind('#') {
        &ref_str[pos + 1..]
    } else {
        ref_str
    }
}

fn extract_json_type_str(obj: &Map<String, Value>) -> Option<&str> {
    match obj.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null"),
        _ => None,
    }
}

fn map_json_scalar_type(json_type: &str, format: Option<&str>) -> String {
    if let Some(fmt) = format {
        match fmt {
            "date-time" => return "xsd:dateTime".to_string(),
            "date" => return "xsd:date".to_string(),
            "time" => return "xsd:time".to_string(),
            "uri" | "iri" => return "xsd:anyURI".to_string(),
            "int32" => return "xsd:int".to_string(),
            "int64" => return "xsd:long".to_string(),
            "float" => return "xsd:float".to_string(),
            "double" => return "xsd:double".to_string(),
            _ => {}
        }
    }
    normalize_xsd_datatype(json_type)
}

fn extract_json_unit(obj: &Map<String, Value>) -> Option<String> {
    for key in ["unit", "units", "x-unit", "x-units"] {
        if let Some(u) = obj.get(key).and_then(Value::as_str) {
            if !u.trim().is_empty() {
                return Some(u.trim().to_string());
            }
        }
    }
    None
}

fn json_desc(obj: &Map<String, Value>) -> Option<String> {
    let title = obj.get("title").and_then(Value::as_str).map(str::trim);
    let desc = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim);
    match (title, desc) {
        (Some(t), Some(d)) if !t.is_empty() && !d.is_empty() => {
            if d.to_lowercase().contains(&t.to_lowercase()) {
                Some(d.to_string())
            } else {
                Some(format!("{}: {}", t, d))
            }
        }
        (_, Some(d)) if !d.is_empty() => Some(d.to_string()),
        (Some(t), _) if !t.is_empty() => Some(t.to_string()),
        _ => None,
    }
}

fn sanitize_schema_title(title: &str) -> String {
    title
        .split_whitespace()
        .map(capitalize_first)
        .collect::<String>()
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_json_schema_defs_and_all_of() {
        let schema = r##"{
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/der.schema.json",
            "$defs": {
                "ConnectStatus": {
                    "type": "string",
                    "description": "Grid interconnection status.",
                    "enum": ["CONNECTED", "DISCONNECTED", "FAULT"]
                },
                "Equipment": {
                    "type": "object",
                    "description": "Base power system equipment.",
                    "required": ["mrid"],
                    "properties": {
                        "mrid": { "type": "string", "description": "Master resource identifier." }
                    }
                },
                "SmartInverter": {
                    "title": "Smart Inverter",
                    "description": "IEEE 1547 compliant inverter unit.",
                    "allOf": [
                        { "$ref": "#/$defs/Equipment" },
                        {
                            "required": ["ratedPowerW", "status"],
                            "properties": {
                                "ratedPowerW": { "type": "number", "unit": "W", "description": "Nameplate active power rating." },
                                "status": { "$ref": "#/$defs/ConnectStatus" }
                            }
                        }
                    ]
                }
            }
        }"##;

        let ctx = parse_json_schema_str(schema, "der.schema.json").unwrap();
        assert_eq!(ctx.classes.len(), 2);
        assert_eq!(ctx.enumerations.len(), 1);

        let inv = ctx.find_class("SmartInverter").unwrap();
        assert_eq!(inv.parent_class.as_deref(), Some("Equipment"));

        let rated = ctx.find_data_property("ratedPowerW").unwrap();
        assert_eq!(rated.unit.as_deref(), Some("W"));
        assert_eq!(rated.min_cardinality, Some(1));

        let status_op = ctx.find_object_property("status").unwrap();
        assert_eq!(status_op.range.as_deref(), Some("ConnectStatus"));
    }
}
