use owlscribe::ontology::mcguinness_builder::{ClassDefinition, McGuinnessOntologyInput};
use owlscribe::ontology::serializer::OntologyFormat;
use owlscribe::ontology::staging::STAGED_INVENTORY;
use owlscribe::parser::spec_profile::SpecType;
use owlscribe::parser::term_extractor::TermExtractor;
use owlscribe::schema::SupportingSchemaFilter;
use owlscribe::tools::{
    call_tool,
    generate_owl::{self, GenerateOwlOntologyArgs, GenerateOwlOntologyResponse},
    load_supporting_schemas::{
        self, LoadSupportingSchemasArgs, LoadSupportingSchemasResponse,
    },
    propose_ontology_terms::{self, ProposeOntologyTermsArgs},
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

static SESSION_TEST_LOCK: Mutex<()> = Mutex::new(());

fn temp_fixture_dir(test_name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("owlscribe_schema_test_{}", test_name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn test_standalone_nsd_to_owl_with_module_filter_no_pdf() {
    let _guard = SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_fixture_dir("standalone_nsd");
    let nsd_7_3 = dir.join("iec61850_7_3.nsd");
    let nsd_7_4 = dir.join("iec61850_7_4.nsd");
    let nsd_docs = dir.join("iec61850_en.nsd");

    fs::write(
        &nsd_7_3,
        r#"<?xml version="1.0" encoding="UTF-8"?>
        <NS id="IEC 61850-7-3">
            <Enumerations>
                <Enumeration name="HealthKind" descID="D_Health">
                    <Literal name="Ok" literalVal="1" descID="D_Ok"/>
                    <Literal name="Warning" literalVal="2"/>
                    <Literal name="Alarm" literalVal="3"/>
                </Enumeration>
            </Enumerations>
            <CDCs>
                <CDC name="MV" descID="D_MV">
                    <DataAttribute name="instMag" type="FLOAT32" typeKind="BASIC" fc="MX" presCond="M" descID="D_instMag"/>
                </CDC>
                <CDC name="ENS" descID="D_ENS">
                    <DataAttribute name="stVal" type="HealthKind" typeKind="ENUMERATED" fc="ST" presCond="M"/>
                </CDC>
            </CDCs>
        </NS>"#,
    )
    .unwrap();

    fs::write(
        &nsd_7_4,
        r#"<?xml version="1.0" encoding="UTF-8"?>
        <NS id="IEC 61850-7-4">
            <LNClasses>
                <AbstractLNClass name="DomainLN" isAbstract="true">
                    <DataObject name="PhyHealth" type="ENS" presCond="M"/>
                </AbstractLNClass>
                <LNClass name="MMXU" base="DomainLN" group="M" titleID="T_MMXU" descID="D_MMXU">
                    <DataObject name="TotW" type="MV" presCond="M" descID="D_TotW"/>
                </LNClass>
                <LNClass name="PTRC" base="DomainLN" group="P" desc="Protection trip conditioning">
                    <DataObject name="Tr" type="ENS" presCond="M"/>
                </LNClass>
            </LNClasses>
        </NS>"#,
    )
    .unwrap();

    fs::write(
        &nsd_docs,
        r#"<?xml version="1.0" encoding="UTF-8"?>
        <Translation lang="en">
            <Docs>
                <Doc id="T_MMXU">Measurement</Doc>
                <Doc id="D_MMXU">Three-phase power system operational measurement node.</Doc>
                <Doc id="D_TotW">Total active three-phase power.</Doc>
                <Doc id="D_MV">Measured analogue value common data class.</Doc>
                <Doc id="D_ENS">Enumerated status common data class.</Doc>
                <Doc id="D_instMag">Instantaneous deadbanded float magnitude.</Doc>
                <Doc id="D_Health">Equipment health status enumeration.</Doc>
                <Doc id="D_Ok">Normal healthy status.</Doc>
            </Docs>
        </Translation>"#,
    )
    .unwrap();

    // Reset session state cleanly
    if let Ok(mut inv) = STAGED_INVENTORY.lock() {
        inv.clear();
        inv.clear_supporting_schema();
    }

    // Load directory of .nsd files, filtering to LN_M (Metering) and staging skeleton directly!
    let load_res = load_supporting_schemas::execute(LoadSupportingSchemasArgs {
        schema_paths: Some(vec![dir.to_string_lossy().to_string()]),
        format: None,
        filter: Some(SupportingSchemaFilter {
            modules: Some(vec!["LN_M".to_string()]),
            ..Default::default()
        }),
        mode: Some("stage_skeleton".to_string()),
        clear_existing: Some(true),
        clear_staged_terms: Some(true),
    });
    assert!(
        load_res.is_error.is_none(),
        "load_supporting_schemas failed: {:?}",
        load_res.content
    );

    let load_resp: LoadSupportingSchemasResponse =
        serde_json::from_str(&load_res.content[0].text).unwrap();
    assert!(load_resp.staged_to_inventory);
    assert!(load_resp.available_modules.iter().any(|m| m.module_id == "LN_M"));
    assert!(load_resp.available_modules.iter().any(|m| m.module_id == "LN_P"));

    // Generate OWL 2 ontology directly WITHOUT any PDF!
    let gen_res = generate_owl::execute(GenerateOwlOntologyArgs {
        input: McGuinnessOntologyInput {
            ontology_iri: "https://iec.ch/61850/7-4#".to_string(),
            prefix: Some("iec61850".to_string()),
            classes: vec![],
            object_properties: vec![],
            data_properties: vec![],
            individuals: vec![],
            imports: vec![],
            base_ontology_path: None,
            base_ontology_content: None,
            class_mappings: vec![],
            property_mappings: vec![],
            saref_patterns: vec![],
        },
        format: Some(OntologyFormat::Turtle),
    });
    assert!(gen_res.is_error.is_none());

    let gen_resp: GenerateOwlOntologyResponse =
        serde_json::from_str(&gen_res.content[0].text).unwrap();
    let ttl = &gen_resp.serialized_ontology;

    // MMXU, DomainLN, MV, ENS, HealthKind should be included; PTRC (LN_P) should be filtered out!
    assert!(ttl.contains("<https://iec.ch/61850/7-4#MMXU> a owl:Class ."));
    assert!(ttl.contains("<https://iec.ch/61850/7-4#MMXU> rdfs:subClassOf <https://iec.ch/61850/7-4#DomainLN> ."));
    assert!(!ttl.contains("PTRC"));
    // Verify <Doc id="..."> description resolved into rdfs:comment
    assert!(ttl.contains("Three-phase power system operational measurement node."));
    // Verify FC=MX and PresCond=M captured on instMag data property
    assert!(ttl.contains("[FC: MX]"));
    // Verify presCond="M" became owl:someValuesFrom restriction!
    assert!(ttl.contains("owl:Restriction"));
    assert!(ttl.contains("owl:someValuesFrom <https://iec.ch/61850/7-4#MV>"));
    // Verify HealthKind enumeration individuals emitted
    assert!(ttl.contains("<https://iec.ch/61850/7-4#HealthKind_Ok> a owl:NamedIndividual ."));

    if let Ok(mut inv) = STAGED_INVENTORY.lock() {
        inv.clear();
        inv.clear_supporting_schema();
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_hybrid_xsd_and_sunspec_json_enriched_by_spec_prose() {
    let _guard = SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_fixture_dir("hybrid_xsd_json");
    let xsd_path = dir.join("sep_subset.xsd");
    let json_path = dir.join("sunspec_704.json");

    fs::write(
        &xsd_path,
        r#"<?xml version="1.0" encoding="UTF-8"?>
        <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"
                   targetNamespace="urn:ieee:std:2030.5:ns">
            <xs:complexType name="Resource">
                <xs:annotation><xs:documentation>Base addressable REST resource.</xs:documentation></xs:annotation>
            </xs:complexType>
            <xs:complexType name="DERControl">
                <xs:annotation><xs:documentation>Scheduled distributed energy resource control event.</xs:documentation></xs:annotation>
                <xs:complexContent>
                    <xs:extension base="Resource">
                        <xs:sequence>
                            <xs:element name="randomizeStart" type="xs:short" minOccurs="0"/>
                        </xs:sequence>
                    </xs:extension>
                </xs:complexContent>
            </xs:complexType>
        </xs:schema>"#,
    )
    .unwrap();

    fs::write(
        &json_path,
        r#"{
            "id": 704,
            "group": {
                "name": "DERCtlAC",
                "label": "DER AC Controls",
                "desc": "SunSpec AC active and reactive power control group.",
                "points": [
                    {
                        "name": "WMaxLimPct",
                        "type": "int16",
                        "units": "%WMax",
                        "mandatory": "M",
                        "desc": "Active power output limit percentage."
                    }
                ]
            }
        }"#,
    )
    .unwrap();

    if let Ok(mut inv) = STAGED_INVENTORY.lock() {
        inv.clear();
        inv.clear_supporting_schema();
    }

    // 1. Load both XSD + SunSpec JSON via MCP call_tool in guide_only mode
    let mcp_load = call_tool(
        "load_supporting_schemas",
        Some(json!({
            "schema_paths": [
                xsd_path.to_string_lossy(),
                json_path.to_string_lossy()
            ],
            "mode": "guide_only",
            "clear_staged_terms": true
        })),
    );
    assert!(mcp_load.is_error.is_none());

    // 2. Parse specification prose that references DERControl and WMaxLimPct WITHOUT colon definitions
    let active_schema = STAGED_INVENTORY
        .lock()
        .unwrap()
        .supporting_schema
        .clone()
        .expect("supporting schema must be in session");

    let spec_text = r#"
IEEE 1547.1 / IEEE 2030.5 Interoperability Clause 6.4
When executing active power curtailment, the DERControl event SHALL supersede default autonomous curves.
The inverter MUST apply WMaxLimPct within the configured ramp time window.
"#;

    let extracted = TermExtractor::parse_raw_text_with_schema(
        spec_text,
        "IEEE 2030.5 Clause 6.4",
        Some(SpecType::Ieee),
        Some(0.3),
        None,
        Some(&active_schema),
    )
    .unwrap();

    let der_cand = extracted
        .step3_term_enumeration
        .term_candidates
        .iter()
        .find(|c| c.term == "DERControl")
        .expect("DERControl should be detected from prose");
    assert_eq!(der_cand.inferred_owl_kind.as_deref(), Some("owl:Class"));
    assert_eq!(der_cand.inferred_parent.as_deref(), Some("Resource"));
    assert!(der_cand.rfc2119_keywords.contains(&"SHALL".to_string()));

    let wmax_cand = extracted
        .step3_term_enumeration
        .term_candidates
        .iter()
        .find(|c| c.term == "WMaxLimPct")
        .expect("WMaxLimPct should be detected from prose");
    assert_eq!(
        wmax_cand.inferred_owl_kind.as_deref(),
        Some("owl:DatatypeProperty")
    );
    assert_eq!(wmax_cand.inferred_range.as_deref(), Some("xsd:short"));

    // 3. Stage full schema + propose PDF-enriched class comment (intentionally omitting parent_class to verify schema structure wins!)
    let propose_res = propose_ontology_terms::execute(ProposeOntologyTermsArgs {
        section: Some("Clause 6.4 Active Power Curtailment".to_string()),
        stage_all_loaded_schemas: Some(true),
        classes: Some(vec![ClassDefinition {
            name: "DERControl".to_string(),
            parent_class: None, // Schema parent "Resource" MUST be preserved!
            comment: Some(
                "Normative Rule: SHALL supersede default autonomous curves during curtailment."
                    .to_string(),
            ),
        }]),
        ..Default::default()
    });
    assert!(propose_res.is_error.is_none());

    // 4. Generate final OWL 2 Turtle ontology
    let gen_res = call_tool(
        "generate_owl_ontology",
        Some(json!({
            "ontology_iri": "https://smartgrid.ieee.org/der-interop#",
            "format": "turtle"
        })),
    );
    assert!(gen_res.is_error.is_none());
    let gen_resp: GenerateOwlOntologyResponse =
        serde_json::from_str(&gen_res.content[0].text).unwrap();
    let ttl = &gen_resp.serialized_ontology;

    // Schema hierarchy preserved (DERControl subClassOf Resource) AND both Schema + Spec comments present!
    assert!(ttl.contains("<https://smartgrid.ieee.org/der-interop#DERControl> rdfs:subClassOf <https://smartgrid.ieee.org/der-interop#Resource> ."));
    assert!(ttl.contains("Scheduled distributed energy resource control event."));
    assert!(ttl.contains("SHALL supersede default autonomous curves"));
    // SunSpec unit and mandatory restriction present
    assert!(ttl.contains("[Unit: %WMax]"));
    assert!(ttl.contains("owl:onProperty <https://smartgrid.ieee.org/der-interop#WMaxLimPct>"));

    if let Ok(mut inv) = STAGED_INVENTORY.lock() {
        inv.clear();
        inv.clear_supporting_schema();
    }
    let _ = fs::remove_dir_all(&dir);
}
