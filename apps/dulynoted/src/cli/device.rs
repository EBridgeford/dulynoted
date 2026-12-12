//! `device list` and `device revoke`: which phones hold a credential.
use std::process::ExitCode;

use dulynoted_store::{Device, Location};

use super::{Command, checked_name, emit, emit_json, fail, json_flag, open_existing};
use crate::iso8601;

pub(crate) fn command(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Err("`device` needs a command: list or revoke".to_owned()),
        [word, tail @ ..] => match word.as_str() {
            "list" => Ok(Command::DeviceList {
                json: json_flag(tail, "device list")?,
            }),
            "revoke" => match tail {
                [name] => Ok(Command::DeviceRevoke {
                    name: checked_name("device", name)?.to_owned(),
                }),
                [] => Err("`device revoke` needs a device name".to_owned()),
                [_, _, ..] => Err("`device revoke` takes exactly one device name".to_owned()),
            },
            other => Err(format!(
                "unknown device command {other:?}; use list or revoke"
            )),
        },
    }
}

pub(crate) fn list(location: &Location, node: Option<&str>, json: bool) -> ExitCode {
    let store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    let devices = match store.device_list() {
        Ok(devices) => devices,
        Err(error) => return fail(&error.to_string()),
    };
    if json {
        let document: Vec<serde_json::Value> = devices.iter().map(device_json).collect();
        return emit_json(&document);
    }
    let mut out = String::new();
    for device in &devices {
        let name = &device.name;
        let created = iso8601(device.created_ms);
        let last_seen = match device.last_seen_ms {
            Some(ms) => iso8601(ms),
            None => "never".to_owned(),
        };
        out.push_str(&format!(
            "{name}  created {created}  last seen {last_seen}\n"
        ));
    }
    emit(&out)
}

fn device_json(device: &Device) -> serde_json::Value {
    serde_json::json!({
        "name": &device.name,
        "createdMs": device.created_ms,
        "lastSeenMs": device.last_seen_ms,
    })
}

pub(crate) fn revoke(location: &Location, node: Option<&str>, name: &str) -> ExitCode {
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    match store.device_revoke(name) {
        Ok(true) => emit(&format!("revoked {name}\n")),
        Ok(false) => fail(&format!("no such device: {name}")),
        Err(error) => fail(&error.to_string()),
    }
}
