use crate::schema::{
    normalize_xsd_datatype, SchemaClassDef, SchemaDataPropertyDef, SchemaEnumMember,
    SchemaEnumerationDef, SchemaFormat, SchemaObjectPropertyDef, SchemaSourceSummary,
    SupportingSchemaContext,
};
use anyhow::{Context, Result};
use serde_json::{Map, Value};

/// Parses Structured Domain Model / Dictionary JSON files such as:
/// 1. SunSpec Information Model JSON (`{ "id": 701, "group": { "name": "DERMeasureAC", "points": [...], "groups": [...] } }`)
/// 2. Explicit dictionary schemas (`{ "classes": [...], "properties": [...], "models": [...] }`)
/// 3. Arrays of point/concept objects (`[ { "name": "...", "type": "...", "units": "...", "description": "..." } ]`)
pub fn parse_json_model_str(json_str: &str, source_path: &str) -> Result<SupportingSchemaContext> {
    let root: Value = serde_json::from_str(json_str)
        .with_context(|| format!("Failed to parse JSON model in '{}'", source_path))?;

    let default_mod = std::path::Path::new(source_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("json_model")
        .to_string();

    let mut classes = Vec::new();
    let mut object_properties = Vec::new();
    let mut data_properties = Vec::new();
    let mut enumerations = Vec::new();

    match &root {
        Value::Object(obj) => {
            if let Some(group_obj) = obj.get("group").and_then(Value::as_object) {
                // SunSpec Information Model JSON format
                let model_mod = if let Some(id) = obj.get("id") {
                    match id {
                        Value::Number(n) => format!("model_{}", n),
                        Value::String(s) => format!("model_{}", s),
                        _ => default_mod.clone(),
                    }
                } else {
                    default_mod.clone()
                };
                parse_sunspec_group(
                    group_obj,
                    None,
                    &model_mod,
                    &mut classes,
                    &mut object_properties,
                    &mut data_properties,
                    &mut enumerations,
                );
            } else {
                parse_dictionary_object(
                    obj,
                    &default_mod,
                    &mut classes,
                    &mut object_properties,
                    &mut data_properties,
                    &mut enumerations,
                );
            }
        }
        Value::Array(arr) => {
            // Check if array of SunSpec models or array of points/entities
            let is_sunspec_list = arr
                .iter()
                .any(|v| v.as_object().map_or(false, |o| o.contains_key("group")));
            if is_sunspec_list {
                for item in arr {
                    if let Some(obj) = item.as_object() {
                        if let Some(group_obj) = obj.get("group").and_then(Value::as_object) {
                            let model_mod = obj
                                .get("id")
                                .and_then(Value::as_u64)
                                .map(|n| format!("model_{}", n))
                                .unwrap_or_else(|| default_mod.clone());
                            parse_sunspec_group(
                                group_obj,
                                None,
                                &model_mod,
                                &mut classes,
                                &mut object_properties,
                                &mut data_properties,
                                &mut enumerations,
                            );
                        }
                    }
                }
            } else {
                parse_entity_or_point_array(
                    arr,
                    Some(&default_mod),
                    &default_mod,
                    &mut classes,
                    &mut object_properties,
                    &mut data_properties,
                    &mut enumerations,
                );
            }
        }
        _ => {
            return Err(anyhow::anyhow!(
                "JSON model must be an object or array in '{}'",
                source_path
            ));
        }
    }

    let summary = SchemaSourceSummary {
        path: source_path.to_string(),
        detected_format: SchemaFormat::JsonModel,
        namespace: None,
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

fn parse_sunspec_group(
    group: &Map<String, Value>,
    parent_group_class: Option<&str>,
    module: &str,
    classes: &mut Vec<SchemaClassDef>,
    object_properties: &mut Vec<SchemaObjectPropertyDef>,
    data_properties: &mut Vec<SchemaDataPropertyDef>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
) {
    let raw_name = get_str(group, &["name", "id", "label"]).unwrap_or(module);
    let class_name = to_pascal_or_clean(raw_name);
    let label = get_str(group, &["label", "title"]);
    let desc = combine_label_desc(label, get_str(group, &["desc", "description", "detail"]));

    let mut synonyms = Vec::new();
    if let Some(lbl) = label {
        if !lbl.eq_ignore_ascii_case(&class_name) && !lbl.trim().is_empty() {
            synonyms.push(lbl.trim().to_string());
        }
    }
    if raw_name != class_name {
        synonyms.push(raw_name.to_string());
    }

    classes.push(SchemaClassDef {
        name: class_name.clone(),
        module: Some(module.to_string()),
        namespace: None,
        parent_class: None,
        is_abstract: false,
        description: desc.clone(),
        synonyms,
    });

    if let Some(parent_cls) = parent_group_class {
        let count_unbounded = match group.get("count") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(1) != 1,
            Some(Value::String(s)) => s != "1",
            _ => true,
        };
        object_properties.push(SchemaObjectPropertyDef {
            name: format!("has{}", class_name),
            module: Some(module.to_string()),
            domain: Some(parent_cls.to_string()),
            range: Some(class_name.clone()),
            min_cardinality: Some(0),
            max_cardinality: if count_unbounded { None } else { Some(1) },
            presence_condition: None,
            functional_constraint: None,
            description: desc,
        });
    }

    if let Some(points) = group.get("points").and_then(Value::as_array) {
        for pt_val in points {
            let Some(pt) = pt_val.as_object() else {
                continue;
            };
            let Some(pt_name) = get_str(pt, &["name", "id"]) else {
                continue;
            };
            let pt_type = get_str(pt, &["type", "datatype"]).unwrap_or("string");
            // Skip structural SunSpec header/padding registers ID, L, pad unless meaningful
            if matches!(pt_name, "ID" | "L") || pt_type.eq_ignore_ascii_case("pad") {
                continue;
            }

            let pt_label = get_str(pt, &["label", "title"]);
            let pt_desc = combine_label_desc(
                pt_label,
                get_str(pt, &["desc", "description", "detail", "notes"]),
            );
            let unit = get_str(pt, &["units", "unit"]).map(str::to_string);
            let mandatory_raw = get_str(pt, &["mandatory", "presCond", "required"]);
            let is_mandatory = mandatory_raw.map_or(false, |m| {
                m.eq_ignore_ascii_case("M") || m.eq_ignore_ascii_case("true")
            }) || pt
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let min_card = if is_mandatory { Some(1) } else { Some(0) };
            let pres_cond = mandatory_raw.map(str::to_string);

            if let Some(symbols) = pt.get("symbols").and_then(Value::as_array) {
                let members: Vec<SchemaEnumMember> = symbols
                    .iter()
                    .filter_map(Value::as_object)
                    .filter_map(|sym| {
                        let s_name = get_str(sym, &["name", "label", "id"])?;
                        let ord = sym.get("value").map(|v| match v {
                            Value::Number(n) => n.to_string(),
                            Value::String(s) => s.clone(),
                            _ => String::new(),
                        });
                        let s_desc = combine_label_desc(
                            get_str(sym, &["label"]),
                            get_str(sym, &["desc", "description"]),
                        );
                        Some(SchemaEnumMember {
                            name: s_name.to_string(),
                            ordinal: ord.filter(|o| !o.is_empty()),
                            description: s_desc,
                        })
                    })
                    .collect();

                if !members.is_empty() {
                    let enum_name = format!("{}_{}State", class_name, pt_name);
                    enumerations.push(SchemaEnumerationDef {
                        name: enum_name.clone(),
                        module: Some(module.to_string()),
                        namespace: None,
                        description: pt_desc.clone(),
                        members,
                    });
                    object_properties.push(SchemaObjectPropertyDef {
                        name: pt_name.to_string(),
                        module: Some(module.to_string()),
                        domain: Some(class_name.clone()),
                        range: Some(enum_name),
                        min_cardinality: min_card,
                        max_cardinality: Some(1),
                        presence_condition: pres_cond,
                        functional_constraint: None,
                        description: pt_desc,
                    });
                    continue;
                }
            }

            data_properties.push(SchemaDataPropertyDef {
                name: pt_name.to_string(),
                module: Some(module.to_string()),
                domain: Some(class_name.clone()),
                xsd_datatype: normalize_xsd_datatype(pt_type),
                unit,
                min_cardinality: min_card,
                max_cardinality: Some(1),
                presence_condition: pres_cond,
                functional_constraint: None,
                description: pt_desc,
            });
        }
    }

    if let Some(sub_groups) = group.get("groups").and_then(Value::as_array) {
        for sg in sub_groups {
            if let Some(sg_obj) = sg.as_object() {
                parse_sunspec_group(
                    sg_obj,
                    Some(&class_name),
                    module,
                    classes,
                    object_properties,
                    data_properties,
                    enumerations,
                );
            }
        }
    }
}

fn parse_dictionary_object(
    obj: &Map<String, Value>,
    module: &str,
    classes: &mut Vec<SchemaClassDef>,
    object_properties: &mut Vec<SchemaObjectPropertyDef>,
    data_properties: &mut Vec<SchemaDataPropertyDef>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
) {
    // Explicit structured sections: classes / models / entities, properties / points, enumerations
    for cls_key in ["classes", "entities", "types", "concepts"] {
        if let Some(arr) = obj.get(cls_key).and_then(Value::as_array) {
            for item in arr {
                if let Some(c_obj) = item.as_object() {
                    if let Some(name) = get_str(c_obj, &["name", "id", "term", "class"]) {
                        let parent = get_str(c_obj, &["parent", "parent_class", "base", "extends"])
                            .map(str::to_string);
                        let desc = combine_label_desc(
                            get_str(c_obj, &["label", "title"]),
                            get_str(c_obj, &["description", "desc", "comment", "definition"]),
                        );
                        let c_mod = get_str(c_obj, &["module", "group", "category"])
                            .unwrap_or(module)
                            .to_string();

                        classes.push(SchemaClassDef {
                            name: name.to_string(),
                            module: Some(c_mod.clone()),
                            namespace: None,
                            parent_class: parent,
                            is_abstract: false,
                            description: desc,
                            synonyms: Vec::new(),
                        });

                        if let Some(pts) = c_obj
                            .get("points")
                            .or_else(|| c_obj.get("properties"))
                            .or_else(|| c_obj.get("attributes"))
                            .and_then(Value::as_array)
                        {
                            parse_entity_or_point_array(
                                pts,
                                Some(name),
                                &c_mod,
                                classes,
                                object_properties,
                                data_properties,
                                enumerations,
                            );
                        }
                    }
                }
            }
        }
    }

    if let Some(models_arr) = obj.get("models").and_then(Value::as_array) {
        for m in models_arr {
            if let Some(m_obj) = m.as_object() {
                if let Some(grp) = m_obj.get("group").and_then(Value::as_object) {
                    let m_mod = m_obj
                        .get("id")
                        .and_then(Value::as_u64)
                        .map(|n| format!("model_{}", n))
                        .unwrap_or_else(|| module.to_string());
                    parse_sunspec_group(
                        grp,
                        None,
                        &m_mod,
                        classes,
                        object_properties,
                        data_properties,
                        enumerations,
                    );
                } else if let Some(m_name) = get_str(m_obj, &["name", "id"]) {
                    classes.push(SchemaClassDef {
                        name: m_name.to_string(),
                        module: Some(module.to_string()),
                        namespace: None,
                        parent_class: get_str(m_obj, &["parent", "base"]).map(str::to_string),
                        is_abstract: false,
                        description: get_str(m_obj, &["description", "desc"]).map(str::to_string),
                        synonyms: Vec::new(),
                    });
                    if let Some(pts) = m_obj
                        .get("points")
                        .or_else(|| m_obj.get("properties"))
                        .and_then(Value::as_array)
                    {
                        parse_entity_or_point_array(
                            pts,
                            Some(m_name),
                            module,
                            classes,
                            object_properties,
                            data_properties,
                            enumerations,
                        );
                    }
                }
            }
        }
    }

    for prop_key in ["properties", "points", "attributes", "fields"] {
        if let Some(arr) = obj.get(prop_key).and_then(Value::as_array) {
            let owner = if classes.len() == 1 {
                Some(classes[0].name.clone())
            } else {
                None
            };
            parse_entity_or_point_array(
                arr,
                owner.as_deref(),
                module,
                classes,
                object_properties,
                data_properties,
                enumerations,
            );
        }
    }

    // Fallback: key-value map of concept names -> object/string definitions
    if classes.is_empty() && object_properties.is_empty() && data_properties.is_empty() {
        for (key, val) in obj {
            match val {
                Value::String(desc) => {
                    classes.push(SchemaClassDef {
                        name: key.clone(),
                        module: Some(module.to_string()),
                        namespace: None,
                        parent_class: None,
                        is_abstract: false,
                        description: Some(desc.clone()),
                        synonyms: Vec::new(),
                    });
                }
                Value::Object(sub_obj) => {
                    classes.push(SchemaClassDef {
                        name: key.clone(),
                        module: Some(module.to_string()),
                        namespace: None,
                        parent_class: get_str(sub_obj, &["parent", "base"]).map(str::to_string),
                        is_abstract: false,
                        description: get_str(sub_obj, &["description", "desc", "definition"])
                            .map(str::to_string),
                        synonyms: Vec::new(),
                    });
                }
                _ => {}
            }
        }
    }
}

fn parse_entity_or_point_array(
    arr: &[Value],
    default_owner: Option<&str>,
    module: &str,
    classes: &mut Vec<SchemaClassDef>,
    object_properties: &mut Vec<SchemaObjectPropertyDef>,
    data_properties: &mut Vec<SchemaDataPropertyDef>,
    enumerations: &mut Vec<SchemaEnumerationDef>,
) {
    let mut created_fallback_owner = false;

    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = get_str(obj, &["name", "id", "term", "point"]) else {
            continue;
        };
        let kind = get_str(obj, &["kind", "entity_type", "owl_type"]).unwrap_or("");
        let raw_type = get_str(obj, &["type", "datatype", "range"]);
        let domain = get_str(obj, &["domain", "class", "owner"]).or(default_owner);
        let desc = combine_label_desc(
            get_str(obj, &["label", "title"]),
            get_str(obj, &["description", "desc", "comment", "definition"]),
        );
        let unit = get_str(obj, &["units", "unit"]).map(str::to_string);
        let required = obj
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                get_str(obj, &["mandatory", "presCond"])
                    .map_or(false, |m| m.eq_ignore_ascii_case("M"))
            });
        let min_card = if required { Some(1) } else { None };

        if kind.eq_ignore_ascii_case("class")
            || (raw_type.is_none() && unit.is_none() && obj.contains_key("parent"))
        {
            classes.push(SchemaClassDef {
                name: name.to_string(),
                module: Some(module.to_string()),
                namespace: None,
                parent_class: get_str(obj, &["parent", "parent_class", "base"]).map(str::to_string),
                is_abstract: false,
                description: desc,
                synonyms: Vec::new(),
            });
            continue;
        }

        if let Some(dom) = domain {
            if !classes.iter().any(|c| c.name.eq_ignore_ascii_case(dom)) && !created_fallback_owner
            {
                classes.push(SchemaClassDef {
                    name: to_pascal_or_clean(dom),
                    module: Some(module.to_string()),
                    namespace: None,
                    parent_class: None,
                    is_abstract: false,
                    description: None,
                    synonyms: Vec::new(),
                });
                created_fallback_owner = true;
            }
        }
        let owner_clean = domain.map(to_pascal_or_clean);

        if let Some(enum_vals) = obj
            .get("enum")
            .or_else(|| obj.get("symbols"))
            .and_then(Value::as_array)
        {
            let members: Vec<SchemaEnumMember> = enum_vals
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(SchemaEnumMember {
                        name: s.clone(),
                        ordinal: None,
                        description: None,
                    }),
                    Value::Object(so) => Some(SchemaEnumMember {
                        name: get_str(so, &["name", "id", "label"])?.to_string(),
                        ordinal: so.get("value").map(|val| val.to_string()),
                        description: get_str(so, &["desc", "description"]).map(str::to_string),
                    }),
                    _ => None,
                })
                .collect();
            if !members.is_empty() {
                let enum_name = format!("{}Kind", to_pascal_or_clean(name));
                enumerations.push(SchemaEnumerationDef {
                    name: enum_name.clone(),
                    module: Some(module.to_string()),
                    namespace: None,
                    description: desc.clone(),
                    members,
                });
                object_properties.push(SchemaObjectPropertyDef {
                    name: name.to_string(),
                    module: Some(module.to_string()),
                    domain: owner_clean,
                    range: Some(enum_name),
                    min_cardinality: min_card,
                    max_cardinality: Some(1),
                    presence_condition: if required { Some("M".to_string()) } else { None },
                    functional_constraint: None,
                    description: desc,
                });
                continue;
            }
        }

        if kind.eq_ignore_ascii_case("object_property") {
            object_properties.push(SchemaObjectPropertyDef {
                name: name.to_string(),
                module: Some(module.to_string()),
                domain: owner_clean,
                range: raw_type.map(str::to_string),
                min_cardinality: min_card,
                max_cardinality: None,
                presence_condition: if required { Some("M".to_string()) } else { None },
                functional_constraint: None,
                description: desc,
            });
        } else {
            data_properties.push(SchemaDataPropertyDef {
                name: name.to_string(),
                module: Some(module.to_string()),
                domain: owner_clean,
                xsd_datatype: normalize_xsd_datatype(raw_type.unwrap_or("string")),
                unit,
                min_cardinality: min_card,
                max_cardinality: Some(1),
                presence_condition: if required { Some("M".to_string()) } else { None },
                functional_constraint: None,
                description: desc,
            });
        }
    }
}

fn get_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.trim());
            }
        }
    }
    None
}

fn combine_label_desc(label: Option<&str>, desc: Option<&str>) -> Option<String> {
    match (label, desc) {
        (Some(l), Some(d)) if !l.is_empty() && !d.is_empty() => {
            if d.to_lowercase().contains(&l.to_lowercase()) {
                Some(d.to_string())
            } else {
                Some(format!("{}: {}", l, d))
            }
        }
        (Some(l), _) if !l.is_empty() => Some(l.to_string()),
        (_, Some(d)) if !d.is_empty() => Some(d.to_string()),
        _ => None,
    }
}

fn to_pascal_or_clean(raw: &str) -> String {
    if raw.contains('_') || raw.contains('-') || raw.contains(' ') {
        raw.split(&['_', '-', ' '][..])
            .filter(|seg| !seg.is_empty())
            .map(|seg| {
                let mut ch = seg.chars();
                match ch.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + ch.as_str(),
                    None => String::new(),
                }
            })
            .collect()
    } else {
        let mut ch = raw.chars();
        match ch.next() {
            Some(f) if f.is_ascii_lowercase() => {
                f.to_uppercase().collect::<String>() + ch.as_str()
            }
            _ => raw.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_sunspec_model_704_json() {
        let sunspec = r#"{
            "id": 704,
            "group": {
                "name": "DERCtlAC",
                "type": "group",
                "label": "DER AC Controls",
                "desc": "IEEE 1547 AC control settings model.",
                "points": [
                    { "name": "ID", "type": "uint16", "mandatory": "M" },
                    { "name": "L", "type": "uint16", "mandatory": "M" },
                    {
                        "name": "WMaxLimPctEna",
                        "type": "enum16",
                        "mandatory": "M",
                        "label": "Limit Active Power Enable",
                        "desc": "Enable active power limitation control.",
                        "symbols": [
                            { "name": "DISABLED", "value": 0, "desc": "Control disabled" },
                            { "name": "ENABLED", "value": 1, "desc": "Control enabled" }
                        ]
                    },
                    {
                        "name": "WMaxLimPct",
                        "type": "int16",
                        "units": "%WMax",
                        "mandatory": "M",
                        "label": "Limit Active Power Setpoint",
                        "desc": "Active power limit as percentage of WMax."
                    }
                ]
            }
        }"#;

        let ctx = parse_json_model_str(sunspec, "model_704.json").unwrap();
        assert_eq!(ctx.classes.len(), 1);
        assert_eq!(ctx.enumerations.len(), 1);

        let cls = ctx.find_class("DERCtlAC").unwrap();
        assert_eq!(cls.module.as_deref(), Some("model_704"));
        assert!(cls.synonyms.iter().any(|s| s == "DER AC Controls"));

        let wmax = ctx.find_data_property("WMaxLimPct").unwrap();
        assert_eq!(wmax.xsd_datatype, "xsd:short");
        assert_eq!(wmax.unit.as_deref(), Some("%WMax"));
        assert_eq!(wmax.min_cardinality, Some(1));

        let ena = ctx.find_object_property("WMaxLimPctEna").unwrap();
        assert_eq!(ena.range.as_deref(), Some("DERCtlAC_WMaxLimPctEnaState"));
    }
}
