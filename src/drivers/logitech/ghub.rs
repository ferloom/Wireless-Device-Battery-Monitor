//! The wired G903 HERO exposes voltage, which is too high to estimate a charge level while
//! charging. When G HUB is running, ask its local agent for the percentage it displays.
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use tungstenite::{ClientRequestBuilder, Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use windows::{Data::Json::JsonObject, core::HSTRING};

use crate::{drivers::sdi::parent_of_interface, util::Deadline};

const PORT: u16 = 9010;
const TIMEOUT_MS: u64 = 500;
const MAX_MESSAGE_BYTES: usize = 256 * 1024;

pub(super) fn charging_level(hid_path: &str) -> Option<(i32, bool)> {
    let parent_id = parent_of_interface(hid_path)?;
    let timeout = Duration::from_millis(TIMEOUT_MS);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    let stream = TcpStream::connect_timeout(&address, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let uri = format!("ws://{address}/").parse().ok()?;
    let request = ClientRequestBuilder::new(uri).with_header("Origin", "file://").with_sub_protocol("json");
    let config = WebSocketConfig::default().read_buffer_size(8 * 1024).max_message_size(Some(MAX_MESSAGE_BYTES)).max_frame_size(Some(MAX_MESSAGE_BYTES));
    let (mut socket, _) = client_with_config(request, stream, Some(config)).ok()?;

    let devices = get(&mut socket, "batteryhub-devices", "/devices/list")?;
    let id = device_id(&devices, &parent_id)?;
    let battery = get(&mut socket, "batteryhub-battery", &format!("/battery/{id}/state"))?;
    let _ = socket.close(None);
    charging_status(&battery, &id)
}

fn get(socket: &mut WebSocket<TcpStream>, token: &str, path: &str) -> Option<JsonObject> {
    let request = format!(r#"{{"msgId":"{token}","verb":"GET","path":"{path}"}}"#);
    socket.send(Message::Text(request.into())).ok()?;
    let deadline = Deadline::in_ms(TIMEOUT_MS);
    while !deadline.passed() {
        socket.get_ref().set_read_timeout(Some(Duration::from_millis(u64::from(deadline.left_ms().max(1))))).ok()?;
        let Message::Text(message) = socket.read().ok()? else { continue };
        let reply = JsonObject::Parse(&HSTRING::from(message.as_str())).ok()?;
        // G HUB sends its own OPTIONS message as soon as the connection opens.
        if !string(&reply, "msgId").is_some_and(|s| s == token) || !string(&reply, "path").is_some_and(|s| s == path) {
            continue;
        }
        let result = reply.GetNamedObject(&HSTRING::from("result")).ok()?;
        if string(&result, "code").as_deref() == Some("SUCCESS") {
            return reply.GetNamedObject(&HSTRING::from("payload")).ok();
        }
        return None;
    }
    None
}

fn string(object: &JsonObject, field: &str) -> Option<String> {
    object.GetNamedString(&HSTRING::from(field)).ok().map(|s| s.to_string_lossy())
}

fn device_id(devices: &JsonObject, parent_id: &str) -> Option<String> {
    let devices = devices.GetNamedArray(&HSTRING::from("deviceInfos")).ok()?;
    (0..devices.Size().ok()?).filter_map(|i| devices.GetObjectAt(i).ok()).find_map(|device| {
        if string(&device, "state").as_deref() != Some("ACTIVE") || !string(&device, "path")?.eq_ignore_ascii_case(parent_id) {
            return None;
        }
        let id = string(&device, "id")?;
        // The id becomes one segment of a request path.
        (!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))).then_some(id)
    })
}

fn charging_status(battery: &JsonObject, id: &str) -> Option<(i32, bool)> {
    if string(battery, "deviceId").as_deref() != Some(id) {
        return None;
    }
    let full = battery.GetNamedBoolean(&HSTRING::from("fullyCharged")).unwrap_or(false);
    let charging = battery.GetNamedBoolean(&HSTRING::from("charging")).ok()?;
    let percent = battery.GetNamedNumber(&HSTRING::from("percentage")).ok()?;
    ((charging || full) && (0.0..=100.0).contains(&percent) && percent.fract() == 0.0).then_some((percent as i32, full))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_usb_interface_of_the_polled_mouse() {
        let devices = JsonObject::Parse(&HSTRING::from(
            r#"{"deviceInfos":[
            {"id":"dev00000001","state":"ACTIVE","path":"usb\\vid_046d&pid_c091&mi_02\\other"},
            {"id":"dev00000000","state":"ACTIVE","path":"usb\\vid_046d&pid_c091&mi_02\\wanted"}
        ]}"#,
        ))
        .unwrap();
        assert_eq!(device_id(&devices, r"USB\VID_046D&PID_C091&MI_02\wanted").as_deref(), Some("dev00000000"));
        assert_eq!(device_id(&devices, r"USB\VID_046D&PID_C091&MI_02\missing"), None);
    }

    #[test]
    fn accepts_only_valid_charging_readings_for_that_device() {
        let parse = |body: &str| charging_status(&JsonObject::Parse(&HSTRING::from(body)).unwrap(), "dev00000000");
        assert_eq!(parse(r#"{"deviceId":"dev00000000","percentage":93,"charging":true,"fullyCharged":false}"#), Some((93, false)));
        assert_eq!(parse(r#"{"deviceId":"dev00000000","percentage":100,"charging":false,"fullyCharged":true}"#), Some((100, true)));
        assert_eq!(parse(r#"{"deviceId":"dev00000001","percentage":93,"charging":true}"#), None);
        assert_eq!(parse(r#"{"deviceId":"dev00000000","percentage":93,"charging":false}"#), None);
        assert_eq!(parse(r#"{"deviceId":"dev00000000","percentage":101,"charging":true}"#), None);
    }
}
