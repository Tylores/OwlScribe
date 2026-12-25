use crate::mcp::protocol::{McpTool, McpToolCallResult};
use crate::ontology::staging::STAGED_INVENTORY;
use crate::schema::{
    SchemaFormat, SchemaModuleInfo, SchemaSourceSummary, SupportingSchemaFilter,
    SupportingSchemaLoader,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

#[derive(Debug, Default, Deserialize)]
pub struct LoadSupportingSchemasArgs {
    #[serde(default)]
    pub schema_paths: Option<Vec<String>>,
    #[serde(default)]
    pub format: Option<SchemaFormat>,
    #[serde(default)]
    pub filter: Option<SupportingSchemaFilter>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub clear_existing: Option<bool>,
    #[serde(default)]
    pub clear_staged_terms: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SchemaEntityCounts {
    pub classes: usize,
    pub object_properties: usize,
    pub data_properties: usize,
    pub enumerations: usize,
    pub individuals: usize,
    pub restrictions: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LoadSupportingSchemasResponse {
    pub status: String,
    pub mode: String,
    pub sources: Vec<SchemaSourceSummary>,
    pub available_modules: Vec<SchemaModuleInfo>,
    pub active_counts: SchemaEntityCounts,
    pub sample_classes: Vec<String>,
    pub sample_properties: Vec<String>,
    pub staged_to_inventory: bool,
    pub total_staged_classes: usize,
    pub total_staged_restrictions: usize,
    pub guidance: Vec<String>,
}

pub fn tool_definition() -> McpTool {
    McpTool {
        name: "load_supporting_schemas".to_string(),
        description: "Phase 0: Loads supporting standard schemas (.xsd, IEC 61850 .nsd XML including companion <Doc> files, JSON Schema / OpenAPI, and Structured Model JSON such as SunSpec) into session context. Can be used standalone (mode='stage_skeleton') to generate OWL 2 ontologies directly without a PDF, or in 'guide_only' mode (default) to browse/filter large schema modules and guide Phase 1-3 PDF parsing with pre-classification and prose scanning.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "schema_paths": {
                    "type": "array",
                    "description": "File or directory paths to supporting schemas (.xsd, .nsd, .json). Omit to filter or stage from schemas already loaded in the current session.",
                    "items": { "type": "string" }
                },
                "format": {
                    "type": "string",
                    "enum": ["auto", "xsd", "nsd", "json_schema", "json_model"],
                    "description": "Optional format override. Defaults to 'auto'."
                },
                "filter": {
                    "type": "object",
                    "description": "Optional scoping filter for large schemas (e.g., IEC 61850-7-4 LN groups, namespaces, or root types). Automatically includes transitive parent classes, CDCs/complexTypes, and referenced enumerations.",
                    "properties": {
                        "namespaces": { "type": "array", "items": { "type": "string" } },
                        "modules": { "type": "array", "items": { "type": "string" } },
                        "name_prefixes": { "type": "array", "items": { "type": "string" } },
                        "root_types": { "type": "array", "items": { "type": "string" } }
                    }
                },
                "mode": {
                    "type": "string",
                    "enum": ["guide_only", "stage_skeleton"],
                    "description": "'guide_only' (default) stores schema context to guide PDF parsing and selective module browsing. 'stage_skeleton' immediately stages the (filtered or full) schema classes, properties, datatypes, restrictions, and enum individuals into STAGED_INVENTORY so generate_owl_ontology can run with or without a PDF."
                },
                "clear_existing": {
                    "type": "boolean",
                    "description": "Replace previously loaded supporting schemas when schema_paths is provided (default: true). Set to false to merge additional schema files into existing session schemas."
                },
                "clear_staged_terms": {
                    "type": "boolean",
                    "description": "Optional flag to clear previously staged ontology terms before staging a new schema skeleton."
                }
            }
        }),
    }
}

pub fn execute(args: LoadSupportingSchemasArgs) -> McpToolCallResult {
    let mut inventory = match STAGED_INVENTORY.lock() {
        Ok(guard) => guard,
        Err(e) => return McpToolCallResult::error(format!("Staging lock error: {}", e)),
    };

    if args.clear_staged_terms.unwrap_or(false) {
        inventory.clear();
    }

    if let Some(ref raw_paths) = args.schema_paths {
        if !raw_paths.is_empty() {
            let path_bufs: Vec<PathBuf> = raw_paths.iter().map(PathBuf::from).collect();
            let loaded_ctx = match SupportingSchemaLoader::load_paths(&path_bufs, args.format) {
                Ok(ctx) => ctx,
                Err(e) => {
                    return McpToolCallResult::error(format!(
                        "Failed to load supporting schemas: {:#}",
                        e
                    ))
                }
            };

            if args.clear_existing.unwrap_or(true) {
                inventory.set_supporting_schema(loaded_ctx);
            } else {
                inventory.merge_supporting_schema(loaded_ctx);
            }
        }
    }

    let Some(full_schema) = inventory.supporting_schema.clone() else {
        return McpToolCallResult::error(
            "No supporting schemas provided or currently loaded in session. Pass 'schema_paths' with one or more .xsd, .nsd, or .json paths.".to_string(),
        );
    };

    let active_view = match &args.filter {
        Some(f) if !f.is_empty() => {
            let scoped = full_schema.filtered(f);
            // If schema_paths were passed alongside a filter, store the scoped context as active guidance if mode is guide_only,
            // while keeping full_schema's module list visible in response!
            scoped
        }
        _ => full_schema.clone(),
    };

    let defs_preview = active_view.to_ontology_definitions();
    let mode_str = args
        .mode
        .as_deref()
        .unwrap_or("guide_only")
        .to_lowercase();
    let should_stage = mode_str == "stage_skeleton" || mode_str == "stage";

    if should_stage {
        inventory.stage_from_supporting_schema(args.filter.as_ref());
        if !inventory
            .staged_sections
            .iter()
            .any(|s| s == "Supporting Schema Skeleton")
        {
            inventory
                .staged_sections
                .push("Supporting Schema Skeleton".to_string());
        }
    } else if let Some(ref f) = args.filter {
        if !f.is_empty() {
            inventory.set_supporting_schema(active_view.clone());
        }
    }

    let sample_classes: Vec<String> = active_view
        .classes
        .iter()
        .take(15)
        .map(|c| match &c.parent_class {
            Some(p) => format!("{} (extends {})", c.name, p),
            None => c.name.clone(),
        })
        .collect();

    let mut sample_properties: Vec<String> = active_view
        .object_properties
        .iter()
        .take(8)
        .map(|p| {
            format!(
                "{}: {} -> {}",
                p.name,
                p.domain.as_deref().unwrap_or("?"),
                p.range.as_deref().unwrap_or("?")
            )
        })
        .collect();
    for dp in active_view.data_properties.iter().take(8) {
        sample_properties.push(format!(
            "{}: {} -> {}",
            dp.name,
            dp.domain.as_deref().unwrap_or("?"),
            dp.xsd_datatype
        ));
    }

    let guidance = if should_stage {
        vec![
            "Schema skeleton (classes, properties, datatypes, enum individuals, and OWL restrictions) has been staged into STAGED_INVENTORY.".to_string(),
            "Standalone Path (No PDF): Call generate_owl_ontology directly to emit Turtle (.ttl), JSON-LD, OFN, or Mermaid.".to_string(),
            "Hybrid PDF Enrichment Path: Call get_pdf_sections and read_pdf_section on your specification PDF, then propose_ontology_terms to enrich staged schema entities with normative prose and RFC 2119 rules.".to_string(),
        ]
    } else {
        vec![
            "Supporting schema context is active in session memory to guide PDF parsing.".to_string(),
            "To scope a large schema first, inspect 'available_modules' and call load_supporting_schemas with 'filter' (modules, namespaces, name_prefixes, or root_types).".to_string(),
            "Next (with PDF): Call get_pdf_sections (sections are scored by schema_concept_hits) and read_pdf_section to scan prose/tables with pre-classification.".to_string(),
            "Next (without PDF): Re-call load_supporting_schemas with mode='stage_skeleton' (or pass stage_all_loaded_schemas=true to propose_ontology_terms), then call generate_owl_ontology.".to_string(),
        ]
    };

    let resp = LoadSupportingSchemasResponse {
        status: "loaded".to_string(),
        mode: if should_stage {
            "stage_skeleton".to_string()
        } else {
            "guide_only".to_string()
        },
        sources: full_schema.sources,
        available_modules: full_schema.modules,
        active_counts: SchemaEntityCounts {
            classes: active_view.classes.len(),
            object_properties: active_view.object_properties.len(),
            data_properties: active_view.data_properties.len(),
            enumerations: active_view.enumerations.len(),
            individuals: defs_preview.individuals.len(),
            restrictions: defs_preview.restrictions.len(),
        },
        sample_classes,
        sample_properties,
        staged_to_inventory: should_stage,
        total_staged_classes: inventory.classes.len(),
        total_staged_restrictions: inventory.restrictions.len(),
        guidance,
    };

    match serde_json::to_string_pretty(&resp) {
        Ok(json_str) => McpToolCallResult::text(json_str),
        Err(e) => McpToolCallResult::error(format!(
            "Failed to serialize supporting schema response: {}",
            e
        )),
    }
}
