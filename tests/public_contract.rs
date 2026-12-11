use jsonschema::{draft202012, Validator};
use serde_json::{json, Value};
use status_page::clock;
use std::collections::{BTreeSet, HashMap};

fn schema() -> Value {
    serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json"))
        .expect("parse status.schema.json")
}

fn example() -> Value {
    serde_json::from_str(include_str!("../docs/mockups/status/data/example.json")).expect("parse example.json")
}

fn validator(schema: &Value) -> Validator {
    draft202012::options()
        .should_validate_formats(true)
        .build(schema)
        .expect("compile public schema")
}

fn endpoint_validator(schema: &Value, definition: &str) -> Validator {
    // Keep local fragment references rooted in the full set of definitions.
    validator(&json!({"$ref": format!("#/$defs/{definition}"), "$defs": schema["$defs"]}))
}

fn assert_valid(validator: &Validator, name: &str, payload: &Value) {
    if let Err(error) = validator.validate(payload) {
        panic!("Invalid {name} at {} ({error})", error.instance_path());
    }
}

fn entries(value: &Value) -> &[Value] {
    value.as_array().expect("expected an array")
}

fn string(value: &Value) -> &str {
    value.as_str().expect("expected a string")
}

fn by_id<'a>(items: impl IntoIterator<Item = &'a Value>) -> HashMap<&'a str, &'a Value> {
    let mut index = HashMap::new();
    for item in items {
        let id = string(&item["id"]);
        assert!(index.insert(id, item).is_none(), "Duplicate public ID {id}");
    }
    index
}

fn published_events(example: &Value) -> impl Iterator<Item = &Value> {
    [&example["summary"], &example["incidents"]]
        .into_iter()
        .flat_map(|document| {
            entries(&document["incidents"])
                .iter()
                .chain(entries(&document["scheduled_maintenances"]))
        })
}

fn utc_order_key(timestamp: &Value) -> (&str, &str, &str) {
    // Validated UTC timestamps have fixed-width date and time fields.
    let timestamp = string(timestamp).strip_suffix('Z').unwrap();
    let (whole, fraction) = timestamp.split_once('.').unwrap_or((timestamp, ""));
    (&whole[..10], &whole[11..], fraction.trim_end_matches('0'))
}

#[test]
fn test_example_matches_public_schema() {
    let schema = schema();
    draft202012::meta::validate(&schema).expect("validate the Draft 2020-12 schema");
    let validator = validator(&schema);
    let example = example();
    assert_valid(&validator, "combined example", &example);

    let indicators: BTreeSet<_> = entries(&example["banner_variants"])
        .iter()
        .map(|banner| string(&banner["indicator"]))
        .collect();
    assert_eq!(
        indicators,
        BTreeSet::from(["none", "minor", "major", "critical", "maintenance"])
    );

    for (pointer, invalid) in [
        ("/history/components/0/days/0/date", "2026-02-29"),
        ("/summary/page/updated_at", "2026-12-11T25:00:00Z"),
        ("/summary/page/url", "https://example.com/with space"),
    ] {
        let mut mutated = example.clone();
        *mutated.pointer_mut(pointer).expect("example field to mutate") = json!(invalid);
        assert!(!validator.is_valid(&mutated), "Accepted invalid format at {pointer}");
    }
}

#[test]
fn test_endpoint_examples_match_their_definitions() {
    let schema = schema();
    let example = example();
    let summary = &example["summary"];
    for (definition, document) in [
        ("summary", summary),
        ("history", &example["history"]),
        ("incident_list", &example["incidents"]),
    ] {
        assert_valid(&endpoint_validator(&schema, definition), definition, document);
        assert_eq!(
            document["page"], summary["page"],
            "Page metadata differs in {definition}"
        );
    }

    let components = by_id(entries(&summary["components"]));
    let embed_validator = endpoint_validator(&schema, "embed_state");
    for (name, fixture, is_group) in [
        (
            "component.json",
            include_str!("../docs/mockups/status/data/component.json"),
            false,
        ),
        (
            "group.json",
            include_str!("../docs/mockups/status/data/group.json"),
            true,
        ),
    ] {
        let embed: Value = serde_json::from_str(fixture).unwrap_or_else(|error| panic!("Invalid {name} ({error})"));
        assert_valid(&embed_validator, name, &embed);
        let id = string(&embed["id"]);
        let component = components
            .get(id)
            .unwrap_or_else(|| panic!("Missing published component {id} for {name}"));
        assert_eq!(component["group"], is_group, "Wrong group flag for {name}");
        for field in ["name", "status", "data_delayed"] {
            assert_eq!(embed[field], component[field], "Field {field} differs in {name}");
        }
    }

    let detail_validator = endpoint_validator(&schema, "incident_detail");
    for event in published_events(&example) {
        let id = string(&event["id"]);
        let detail = json!({"page": summary["page"], "incident": event});
        assert_valid(&detail_validator, id, &detail);
        for affected in entries(&event["components"]) {
            let component_id = string(&affected["id"]);
            let component = components
                .get(component_id)
                .unwrap_or_else(|| panic!("Event {id} refers to an unpublished component {component_id}"));
            assert_eq!(
                affected["name"], component["name"],
                "Wrong name for {component_id} in event {id}"
            );
        }

        let updates = entries(&event["incident_updates"]);
        assert_eq!(
            updates[0]["status"], event["status"],
            "Latest update status differs for {id}"
        );
        for pair in updates.windows(2) {
            assert!(
                utc_order_key(&pair[0]["display_at"]) >= utc_order_key(&pair[1]["display_at"]),
                "Timeline for {id} is out of order"
            );
        }
    }
}

#[test]
fn test_internal_fields_are_rejected() {
    let validator = endpoint_validator(&schema(), "summary");
    let example = example();
    let summary = &example["summary"];
    assert_valid(&validator, "unmodified summary", summary);

    for (field, value) in [
        ("target", json!("https://target.example.com")),
        ("tenant_id", json!(42)),
        ("org_id", json!(42)),
        ("monitor_id", json!(42)),
        ("monitor_name", json!("Internal monitor")),
        ("beat_message", json!("Internal check result")),
        ("message", json!("Internal check result")),
        ("tags", json!(["internal"])),
    ] {
        let mut mutated = summary.clone();
        mutated["components"][1][field] = value;
        assert!(
            !validator.is_valid(&mutated),
            "Accepted private component field {field}"
        );
    }

    let mut mutated = summary.clone();
    mutated["incidents"][0]["incident_updates"][0]["author_id"] = json!(42);
    assert!(!validator.is_valid(&mutated), "Accepted private update author_id");
}

#[test]
fn test_history_has_90_consecutive_days_and_public_references() {
    let example = example();
    let components = by_id(entries(&example["summary"]["components"]));
    for (&id, component) in &components {
        if let Some(parent) = component["group_id"].as_str() {
            assert_ne!(id, parent, "Component {id} is its own parent");
            assert!(
                components.get(parent).is_some_and(|group| group["group"] == true),
                "Missing published parent group {parent} for {id}"
            );
        }
    }

    let history = &example["history"];
    let series = by_id(entries(&history["components"]));
    let leaves: BTreeSet<_> = components
        .iter()
        .filter_map(|(&id, component)| (component["group"] == false).then_some(id))
        .collect();
    assert_eq!(series.keys().copied().collect::<BTreeSet<_>>(), leaves);

    let date = string(&history["page"]["updated_at"])
        .get(..10)
        .expect("history timestamp date");
    let last_day = clock::parse_stamp(&format!("{date}T00:00:00Z")).expect("parse UTC history date");
    let first_day = last_day - 89 * clock::DAY;
    let events = by_id(published_events(&example));
    for (&id, series) in &series {
        let days = entries(&series["days"]);
        assert_eq!(days.len(), 90, "Wrong history length for {id}");
        for (index, day) in days.iter().enumerate() {
            let date = clock::date(first_day + index as i64 * clock::DAY);
            assert_eq!(day["date"], date, "Wrong UTC date for {id} at history index {index}");
            for reference in entries(&day["incidents"]) {
                let event_id = string(&reference["id"]);
                let event = events
                    .get(event_id)
                    .unwrap_or_else(|| panic!("Unknown event {event_id} for {id} on {date}"));
                assert_eq!(reference["name"], event["name"], "Wrong name for {event_id} on {date}");
                assert!(
                    entries(&event["components"])
                        .iter()
                        .any(|affected| affected["id"] == id),
                    "Event {event_id} does not affect {id} on {date}"
                );
            }
        }
    }
}
