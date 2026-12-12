use jsonschema::draft202012;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use status_page::error;

#[path = "../src/public_json/mod.rs"]
pub mod public_json;

use public_json::{EmbedState, History, IncidentDetail, IncidentList, Summary};

fn assert_schema(definition: &str, document: &Value) {
    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    let validator = draft202012::options()
        .should_validate_formats(true)
        .build(&json!({"$ref": format!("#/$defs/{definition}"), "$defs": schema["$defs"]}))
        .unwrap();
    if let Err(error) = validator.validate(document) {
        panic!("Invalid {definition} at {} ({error})", error.instance_path());
    }
}

fn round_trip<T: DeserializeOwned + Serialize>(definition: &str, input: &Value) {
    let document: T = serde_json::from_value(input.clone()).unwrap();
    let output = serde_json::to_value(document).unwrap();
    assert_schema(definition, &output);
}

#[test]
fn projection_ports_round_trip_the_public_contract() {
    let example: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/example.json")).unwrap();
    round_trip::<Summary>("summary", &example["summary"]);
    round_trip::<History>("history", &example["history"]);
    round_trip::<IncidentList>("incident_list", &example["incidents"]);
    round_trip::<IncidentDetail>(
        "incident_detail",
        &json!({"page": example["summary"]["page"], "incident": example["summary"]["incidents"][0]}),
    );
    for input in [
        include_str!("../docs/mockups/status/data/component.json"),
        include_str!("../docs/mockups/status/data/group.json"),
    ] {
        round_trip::<EmbedState>("embed_state", &serde_json::from_str(input).unwrap());
    }
}
