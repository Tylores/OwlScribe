use crate::mcp::protocol::{McpTool, McpToolCallResult};
use crate::ontology::staging::STAGED_INVENTORY;
use crate::parser::spec_profile::SpecType;
use crate::parser::term_extractor::TermExtractor;
use crate::schema::SupportingSchemaLoader;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

#[derive(Debug, Default, Deserialize)]
pub struct GetPdfSectionsArgs {
    pub pdf_path: String,
    #[serde(default)]
    pub spec_type: Option<SpecType>,
    #[serde(default)]
    pub supporting_schema_paths: Option<Vec<String>>,
}

pub fn tool_definition() -> McpTool {
    McpTool {
        name: "get_pdf_sections".to_string(),
        description: "Phase 1: Returns section titles, section IDs, page ranges, preview snippets, and supporting schema concept hit counts from standard specification PDFs (ISO, IEEE, W3C, NIST, RFCs) so the agent can selectively inspect target standard sections (e.g., Section 3: Definitions & Acronyms, Section 5: Architecture). Alias: get_pdf_toc.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "pdf_path": {
                    "type": "string",
                    "description": "Absolute or relative file path to the specification PDF."
                },
                "spec_type": {
                    "type": "string",
                    "enum": ["iso", "ieee", "w3c", "nist", "rfc", "auto"],
                    "description": "Optional specification format profile override. Defaults to 'auto'."
                },
                "supporting_schema_paths": {
                    "type": "array",
                    "description": "Optional file/directory paths to supporting schemas (.xsd, .nsd, .json) to score section relevance by schema concept density. If omitted, uses any schemas loaded via load_supporting_schemas.",
                    "items": { "type": "string" }
                }
            },
            "required": ["pdf_path"]
        }),
    }
}

pub fn execute(args: GetPdfSectionsArgs) -> McpToolCallResult {
    let path = PathBuf::from(&args.pdf_path);
    if !path.exists() {
        return McpToolCallResult::error(format!(
            "PDF file not found at path: '{}'",
            args.pdf_path
        ));
    }

    let active_schema = match &args.supporting_schema_paths {
        Some(paths) if !paths.is_empty() => {
            let bufs: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            match SupportingSchemaLoader::load_paths(&bufs, None) {
                Ok(ctx) => Some(ctx),
                Err(e) => {
                    return McpToolCallResult::error(format!(
                        "Failed to load supporting schemas: {:#}",
                        e
                    ))
                }
            }
        }
        _ => STAGED_INVENTORY
            .lock()
            .ok()
            .and_then(|inv| inv.supporting_schema.clone()),
    };

    match TermExtractor::get_pdf_sections_with_schema(
        &path,
        args.spec_type,
        active_schema.as_ref(),
    ) {
        Ok(result) => match serde_json::to_string_pretty(&result) {
            Ok(json_str) => McpToolCallResult::text(json_str),
            Err(e) => {
                McpToolCallResult::error(format!("Failed to serialize sections result: {}", e))
            }
        },
        Err(e) => McpToolCallResult::error(format!("Failed to extract PDF sections: {:#}", e)),
    }
}
