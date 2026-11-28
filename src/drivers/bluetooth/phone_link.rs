use std::{fs, path::PathBuf, time::Duration};
use windows::{core::HSTRING, Data::Json::JsonObject};

fn children(object: &JsonObject, field: &str) -> impl Iterator<Item = JsonObject> + use<> {
    let array = object.GetNamedArray(&HSTRING::from(field)).ok();
    let size = array.as_ref().and_then(|a| a.Size().ok()).unwrap_or(0);
    (0..size).filter_map(move |i| array.as_ref()?.GetObjectAt(i).ok())
}

fn status(tooltip: &str) -> Option<(i32, bool)> {
    let level = tooltip.strip_prefix("电池电量剩余 ")?;
    let (number, state) = level.split_once('%')?;
    let percent: u8 = number.parse().ok()?;
    let charging = match state.trim_end_matches('。') {
        "，正在充电" => true,
        "" | "，未在充电" | "，未充电" => false,
        _ => return None,
    };
    (percent <= 100).then_some((i32::from(percent), charging))
}

pub(super) struct Reading {
    pub percent: i32,
    pub charging: bool,
    pub detail: String,
}

fn reported(percent: i32, charging: bool, age: Duration) -> Reading {
    let minutes = age.as_secs() / 60;
    if minutes >= 30 {
        return Reading { percent: -1, charging: false, detail: "手机连接：等待同步".into() };
    }
    let detail = if minutes >= 3 { format!("手机连接：{minutes} 分钟前的读数") } else { "手机连接".into() };
    Reading { percent, charging, detail }
}

pub(super) fn reading(device_name: &str) -> Option<Reading> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(
        "Packages/Microsoft.YourPhone_8wekyb3d8bbwe/LocalState/StartMenu/StartMenuCompanion.json",
    );
    let meta = fs::metadata(&path).ok()?;
    if meta.len() > 2 * 1024 * 1024 {
        return None;
    }
    let data = fs::read_to_string(path).ok()?;
    let (percent, charging) = parse_card(&data, device_name)?;
    Some(reported(percent, charging, meta.modified().ok()?.elapsed().ok()?))
}

fn parse_card(data: &str, device_name: &str) -> Option<(i32, bool)> {
    let card = JsonObject::Parse(&HSTRING::from(data.trim_start_matches('\u{feff}'))).ok()?;
    let spoken = card.GetNamedString(&HSTRING::from("speak")).ok()?.to_string();
    if spoken.strip_suffix(" - 已连接到你的电脑")? != device_name {
        return None;
    }
    // Only the status row has direct columns containing a battery indicator.
    children(&card, "body")
        .flat_map(|row| children(&row, "columns"))
        .flat_map(|column| children(&column, "items"))
        .find_map(|item| status(&item.GetNamedString(&HSTRING::from("tooltip")).ok()?.to_string()))
}

#[test]
fn a_quiet_connected_card_does_not_jump_to_the_coarse_bluetooth_level() {
    let last = reported(97, true, Duration::from_secs(181));
    assert_eq!((last.percent, last.charging), (97, true));
    assert!(last.detail.contains("3 分钟前"));
    let expired = reported(97, true, Duration::from_secs(1800));
    assert_eq!((expired.percent, expired.charging), (-1, false));
}

#[test]
fn chinese_phone_link_status() {
    assert_eq!(status("电池电量剩余 96%，正在充电"), Some((96, true)));
    assert_eq!(status("电池电量剩余 95%"), Some((95, false)));
    assert_eq!(status("电池状态不可用"), None);
    assert_eq!(status("电池电量剩余 104%"), None);
}

#[test]
fn matches_only_the_connected_phone() {
    let card = r#"{"speak":"Test phone - 已连接到你的电脑","body":[{"columns":[{"items":[{"tooltip":"电池电量剩余 96%，正在充电"}]}]}]}"#;
    assert_eq!(parse_card(card, "Test phone"), Some((96, true)));
    assert_eq!(parse_card(card, "Other phone"), None);
    assert_eq!(parse_card(&card.replace("已连接到你的电脑", "已从电脑断开连接"), "Test phone"), None);
}
