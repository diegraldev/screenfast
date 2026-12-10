//! `screenfast record …` commands.

use serde_json::{Value, json};

use super::parse::{Args, CliError, usage};
use super::{Globals, Outcome};

/// Dispatches the `record` subcommand.
pub(crate) fn run(_globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage("`record` needs a subcommand: devices, hex-status"));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "devices" => devices(&args),
        "hex-status" => hex_status(&args),
        other => Err(usage(format!(
            "unknown record subcommand `{other}`; expected devices, hex-status"
        ))),
    }
}

fn device_list(devices: &[ezdit_capture::DeviceOption]) -> Vec<Value> {
    devices
        .iter()
        .map(|device| json!({"id": device.id, "label": device.label}))
        .collect()
}

fn devices(_args: &Args) -> Result<Outcome, CliError> {
    let catalog = ezdit_capture::list_devices();
    let payload = json!({
        "cameras": device_list(&catalog.cameras),
        "microphones": device_list(&catalog.microphones),
        "systemAudio": device_list(&catalog.system_audio),
    });
    let mut lines = vec![format!("Cameras ({}):", catalog.cameras.len())];
    for device in &catalog.cameras {
        lines.push(format!("  {}  {}", device.id, device.label));
    }
    lines.push(format!("Microphones ({}):", catalog.microphones.len()));
    for device in &catalog.microphones {
        lines.push(format!("  {}  {}", device.id, device.label));
    }
    lines.push(format!("System audio ({}):", catalog.system_audio.len()));
    for device in &catalog.system_audio {
        lines.push(format!("  {}  {}", device.id, device.label));
    }
    Ok(Outcome::new(lines.join("\n"), payload))
}

fn hex_status(_args: &Args) -> Result<Outcome, CliError> {
    match ezdit_ml::hex_status_with_pipeline() {
        Ok(status) => {
            let payload = json!({
                "available": true,
                "binary": status.binary.to_string_lossy(),
                "appVersion": status.app_version,
                "running": status.running,
                "model": status.model.as_ref().map(|model| json!({
                    "name": model.name,
                    "language": model.language,
                    "installed": model.installed,
                    "backend": model.backend,
                    "device": model.device,
                })),
                "vocabularyCount": status.vocabulary_count,
                "labs": status.labs,
                "summary": status.summary(),
                "detail": status.detail(),
                "pipeline": status.pipeline_detail(),
            });
            Ok(Outcome::new(status.summary(), payload))
        }
        Err(e) => {
            // Reporting "Hex is not installed here" is a successful probe,
            // not a CLI failure: agents branch on `available`.
            let message = e.to_string();
            Ok(Outcome::new(
                message.clone(),
                json!({"available": false, "error": message}),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn devices_and_hex_status_are_structured() {
        let devices = run_cli(&tokens(&["screenfast", "--json", "record", "devices"]));
        assert_eq!(devices.code, 0, "{}", devices.stderr);
        let json: Value = serde_json::from_str(&devices.stdout).unwrap();
        assert!(json["cameras"].is_array());
        assert!(json["microphones"].is_array());

        let hex = run_cli(&tokens(&["screenfast", "--json", "record", "hex-status"]));
        assert_eq!(hex.code, 0, "{}", hex.stderr);
        let json: Value = serde_json::from_str(&hex.stdout).unwrap();
        assert!(json["available"].is_boolean());
    }

    #[test]
    fn unknown_record_subcommand_is_usage() {
        let run = run_cli(&tokens(&["screenfast", "record", "start"]));
        assert_eq!(run.code, 2);
    }
}
