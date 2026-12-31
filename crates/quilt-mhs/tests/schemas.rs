//! Schema contract: the committed JSON Schemas in `schemas/` are exactly
//! what the Rust types generate (no drift), they parse as JSON, and the
//! serde types round-trip instances losslessly. Non-Rust ports validate
//! against these files; this test is what keeps them honest.

use quilt_mhs::mhs::types::*;
use serde_json::Value;
use std::path::PathBuf;

fn repo_schemas() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

#[test]
fn committed_schemas_match_generated() {
    let dir = repo_schemas();
    for (name, ty) in [
        ("mhs-device-manifest.schema.json", "DeviceManifest"),
        ("mhs-safety-envelope.schema.json", "SafetyEnvelope"),
        ("mhs-command.schema.json", "Command"),
        ("mhs-telemetry-sample.schema.json", "Sample"),
        ("mhs-program-receipt.schema.json", "ProgramReceipt"),
        ("mhs-abort-receipt.schema.json", "AbortReceipt"),
        ("mhs-device-spec.schema.json", "DeviceSpec"),
        ("mhs-scenario.schema.json", "Scenario"),
        ("mhs-wire-error.schema.json", "WireError"),
    ] {
        let committed: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")),
        )
        .unwrap();
        // regenerate from the live types via the same code path as
        // `cargo run --bin gen-schemas`
        let generated = match ty {
            "DeviceManifest" => {
                serde_json::to_value(schemars::schema_for!(DeviceManifest)).unwrap()
            }
            "SafetyEnvelope" => {
                serde_json::to_value(schemars::schema_for!(SafetyEnvelope)).unwrap()
            }
            "Command" => serde_json::to_value(schemars::schema_for!(Command)).unwrap(),
            "Sample" => serde_json::to_value(schemars::schema_for!(Sample)).unwrap(),
            "ProgramReceipt" => {
                serde_json::to_value(schemars::schema_for!(ProgramReceipt)).unwrap()
            }
            "AbortReceipt" => serde_json::to_value(schemars::schema_for!(AbortReceipt)).unwrap(),
            "DeviceSpec" => {
                serde_json::to_value(schemars::schema_for!(quilt_mhs::mhs::file::DeviceSpec))
                    .unwrap()
            }
            "Scenario" => {
                serde_json::to_value(schemars::schema_for!(quilt_mhs::mhs::scenario::Scenario))
                    .unwrap()
            }
            _ => serde_json::to_value(schemars::schema_for!(quilt_mhs::mhs::wire::WireError))
                .unwrap(),
        };
        assert_eq!(
            committed, generated,
            "{name} drifted from types — run `cargo run --bin gen-schemas`"
        );
    }
}

#[test]
fn manifest_round_trips() {
    let m = quilt_mhs::mhs::mock::mock_arm();
    let json = serde_json::to_string(&m).unwrap();
    let back: DeviceManifest = serde_json::from_str(&json).unwrap();
    assert_eq!(m, back);
    // the envelope and a sample too
    let s = Sample {
        device: "d".into(),
        channel: "c".into(),
        value: MhsValue::Float(1.5),
        t: 2.0,
    };
    assert_eq!(
        serde_json::from_str::<Sample>(&serde_json::to_string(&s).unwrap()).unwrap(),
        s
    );
}

#[test]
fn examples_parse_into_types() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    // The vocabulary scan covers the top-level examples and the fleet
    // adapter proofs under examples/fleet/. The fleet directory is
    // optional on purpose: a tree without proofs still passes.
    for dir in [root.clone(), root.join("fleet")] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let v: Value =
                serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            // every example declares which type it exemplifies
            let ty = v["$type"]
                .as_str()
                .expect("examples carry a $type discriminator")
                .to_string();
            // The vocabulary examples are parsed as the bare types, so the
            // `$`-namespaced fields are removed first: `$type` is the
            // discriminator and `$note`/`$witness` are the fleet proofs'
            // doc-extension namespace (the manifest vocabulary is strict and
            // refuses unknown fields on purpose — doc fields must never
            // fake their way into a wire type).
            let mut bare = v.clone();
            if let Some(obj) = bare.as_object_mut() {
                obj.retain(|k, _| !k.starts_with('$'));
            }
            match ty.as_str() {
                "DeviceManifest" => {
                    let _: DeviceManifest = serde_json::from_value(bare).unwrap();
                }
                "SafetyEnvelope" => {
                    let _: SafetyEnvelope = serde_json::from_value(bare).unwrap();
                }
                "Command" => {
                    let _: Command = serde_json::from_value(bare).unwrap();
                }
                "Sample" => {
                    let _: Sample = serde_json::from_value(bare).unwrap();
                }
                // Round-2 runnable scenarios: the typed file format behind the
                // cookbook. `tests/scenarios.rs` runs each one; here it only
                // has to parse.
                "Scenario" => {
                    let _: quilt_mhs::mhs::scenario::Scenario =
                        serde_json::from_value(v.clone()).unwrap();
                }
                // Phase-215 scenario files: vocabulary-only until the scenario
                // runner lands. We still hold them to their contract: every
                // step is a real Command, every MCP argument set names a device
                // and a channel, every CLI session is a list of command lines.
                "Program" => {
                    let steps = v["steps"].as_array().expect("Program.steps is an array");
                    assert!(
                        !steps.is_empty(),
                        "{}: Program with no steps",
                        path.display()
                    );
                    for s in steps {
                        let _: Command = serde_json::from_value(s.clone())
                            .unwrap_or_else(|e| panic!("{}: bad step: {e}", path.display()));
                    }
                }
                "McpToolTrace" => {
                    assert!(v["tool"].is_string(), "{}: tool name", path.display());
                    assert!(
                        v["arguments"]["device"].is_string(),
                        "{}: arguments.device",
                        path.display()
                    );
                    assert!(
                        v["arguments"]["channel"].is_string(),
                        "{}: arguments.channel",
                        path.display()
                    );
                    assert!(
                        v["expected_return"]["device"].is_string(),
                        "{}: expected_return",
                        path.display()
                    );
                }
                "CliSession" => {
                    let cmds = v["commands"]
                        .as_array()
                        .expect("CliSession.commands is an array");
                    assert!(!cmds.is_empty(), "{}: empty session", path.display());
                    assert!(
                        cmds.iter().all(|c| c.is_string()),
                        "{}: commands are strings",
                        path.display()
                    );
                }
                // Fleet adapter proofs: a witnessed program receipt IS the
                // committed wire type (the three real fields), so it parses
                // as one; the `$witness` sidecar stays outside it.
                "ProgramReceipt" => {
                    let _: ProgramReceipt = serde_json::from_value(bare).unwrap();
                }
                // A SampleBatch is a batch envelope used by the telemetry
                // proof to expand one real box-state snapshot into many
                // Samples. The batch fields are documentation; what the port
                // consumes is `samples[]`, and every element must be a real
                // Sample (same idiom as Program.steps over Commands).
                "SampleBatch" => {
                    let arr = v["samples"]
                        .as_array()
                        .expect("SampleBatch.samples is an array");
                    assert!(
                        !arr.is_empty(),
                        "{}: SampleBatch with no samples",
                        path.display()
                    );
                    for s in arr {
                        let _: Sample = serde_json::from_value(s.clone())
                            .unwrap_or_else(|e| panic!("{}: bad sample: {e}", path.display()));
                    }
                }
                other => panic!("unknown $type {other}"),
            }
        }
    }
}
