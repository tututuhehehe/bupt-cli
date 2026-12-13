//! Public where-to-study classrooms source for graduate and anonymous
//! callers.
//!
//! One anonymous GET of the fixed endpoint returns both campuses; the
//! selected campus is picked locally. Parsing is strict: a malformed
//! matrix, an unknown cell state, a stale (non-Beijing-today) update time,
//! or missing data rejects the whole query as an upstream error instead of
//! fabricating an empty day. A complete matrix in which every room is
//! occupied is a legitimate all-busy result.

use super::Date;
use crate::cli::{CliError, CliResult};
use crate::transport::classrooms_scope::PUBLIC_CLASSROOMS_URL;
use crate::transport::{Request, Transport};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

const PERIOD_COUNT: usize = 14;

struct Room {
    name: String,
    capacity: Option<Value>,
    can_trust: Option<bool>,
}

struct Building {
    id: u64,
    name: String,
    rooms: Vec<Room>,
    matrix: Vec<Vec<i64>>,
}

/// Fetch the public payload once and validate it against `now_unix_seconds`,
/// captured by the injected clock immediately after the response arrives.
pub(super) fn fetch_classrooms(
    transport: &mut dyn Transport,
    campus: &str,
    now: &dyn Fn() -> i64,
) -> CliResult<Value> {
    campus_name(campus)?;
    let request = Request {
        method: "GET",
        url: PUBLIC_CLASSROOMS_URL.to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let response = transport.send(request)?;
    let now_unix_seconds = now();
    if response.status != 200 {
        return Err(upstream("服务返回非成功状态"));
    }
    let text = String::from_utf8(response.body).map_err(|_| upstream("响应不是有效文本"))?;
    let top: Value = serde_json::from_str(&text).map_err(|_| upstream("响应不是有效 JSON"))?;
    classrooms_payload(campus, &top, now_unix_seconds)
}

/// Validate one decoded public response and build the shared output shell.
/// `now_unix_seconds` is the single clock sample taken on receipt.
pub(super) fn classrooms_payload(
    campus: &str,
    top: &Value,
    now_unix_seconds: i64,
) -> CliResult<Value> {
    let selected_name = campus_name(campus)?;
    let object = top
        .as_object()
        .ok_or_else(|| upstream("响应外壳不是对象"))?;
    let code_ok =
        matches!(object.get("code"), Some(Value::Number(code)) if code.as_f64() == Some(0.0));
    if !code_ok {
        return Err(upstream("服务业务状态不成功"));
    }
    let data = object
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("响应缺少数据"))?;

    let update_at = data
        .get("update_at")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| upstream("响应缺少更新时间"))?;
    let update_unix_seconds =
        parse_rfc3339_unix(update_at).ok_or_else(|| upstream("响应更新时间无法解析"))?;
    if beijing_date(update_unix_seconds) != beijing_date(now_unix_seconds) {
        return Err(upstream("响应更新时间不是北京时间今天"));
    }

    let fallback_map = data
        .get("is_fallback")
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("推算标记字段不是对象"))?;
    let selected_fallback = match fallback_map.get(selected_name) {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(upstream("推算标记不是布尔值")),
    };

    let campus_map = data
        .get("campus_info_map")
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("响应缺少校区数据"))?;
    let campus_object = campus_map
        .get(selected_name)
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("响应缺少选中校区"))?;
    let building_map = campus_object
        .get("building_info_map")
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("选中校区缺少楼宇数据"))?;
    if building_map.is_empty() {
        return Err(upstream("选中校区没有楼宇数据"));
    }

    let mut buildings: Vec<Building> = Vec::new();
    let mut seen_building_ids: HashSet<u64> = HashSet::new();
    for (id_text, value) in building_map {
        let id = parse_decimal_id(id_text).ok_or_else(|| upstream("楼宇标识不是非负十进制数"))?;
        if !seen_building_ids.insert(id) {
            return Err(upstream("楼宇标识重复"));
        }
        buildings.push(parse_building(id, value)?);
    }
    buildings.sort_by_key(|building| building.id);

    let total_rooms: usize = buildings.iter().map(|building| building.rooms.len()).sum();
    if total_rooms == 0 {
        return Err(upstream("选中校区没有可识别的教室"));
    }

    let any_untrusted = buildings
        .iter()
        .flat_map(|building| &building.rooms)
        .any(|room| room.can_trust != Some(true));
    let estimated = selected_fallback || any_untrusted;

    let mut periods: Vec<Value> = Vec::with_capacity(PERIOD_COUNT);
    for period in 0..PERIOD_COUNT {
        let mut rooms: Vec<Value> = Vec::new();
        for building in &buildings {
            for (index, room) in building.rooms.iter().enumerate() {
                if building.matrix[period][index] == 0 {
                    rooms.push(json!({
                        "name": format!("{}-{}", building.name, room.name),
                        "capacity": room.capacity.clone().unwrap_or(Value::Null),
                    }));
                }
            }
        }
        periods.push(json!({"raw": "", "rooms": rooms}));
    }

    Ok(json!({
        "campus": campus,
        "source": "where_to_study",
        "updated_at": update_at,
        "estimated": estimated,
        "count": PERIOD_COUNT,
        "periods": periods,
    }))
}

fn campus_name(campus: &str) -> CliResult<&'static str> {
    match campus {
        "01" => Ok("西土城"),
        "04" => Ok("沙河"),
        _ => Err(CliError::new(
            2,
            "usage",
            "--campus must be 01 (西土城) or 04 (沙河)",
            "",
        )),
    }
}

fn parse_building(id: u64, value: &Value) -> CliResult<Building> {
    let object = value
        .as_object()
        .ok_or_else(|| upstream("楼宇数据不是对象"))?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| upstream("楼宇名称缺失或为空"))?
        .to_owned();

    let room_map = object
        .get("classroom_info_map")
        .and_then(Value::as_object)
        .ok_or_else(|| upstream("楼宇缺少教室数据"))?;
    let mut rooms_by_id: BTreeMap<u64, Room> = BTreeMap::new();
    for (id_text, room_value) in room_map {
        let room_id =
            parse_decimal_id(id_text).ok_or_else(|| upstream("教室标识不是非负十进制数"))?;
        if rooms_by_id.contains_key(&room_id) {
            return Err(upstream("教室标识重复"));
        }
        rooms_by_id.insert(room_id, parse_room(room_value)?);
    }
    // Room ids are matrix column numbers and must run 0..n contiguously.
    // Comparing the sorted keys against their positions rejects sparse or
    // huge ids without ever allocating by a remote-supplied maximum.
    for (expected, room_id) in rooms_by_id.keys().enumerate() {
        if *room_id != expected as u64 {
            return Err(upstream("教室标识不从 0 起连续"));
        }
    }
    let rooms: Vec<Room> = rooms_by_id.into_values().collect();

    let matrix_rows = object
        .get("class_matrix")
        .and_then(Value::as_array)
        .ok_or_else(|| upstream("楼宇缺少节次矩阵"))?;
    if matrix_rows.len() != PERIOD_COUNT {
        return Err(upstream("节次矩阵不是 14 行"));
    }
    let mut matrix: Vec<Vec<i64>> = Vec::with_capacity(PERIOD_COUNT);
    for row in matrix_rows {
        let cells = row
            .as_array()
            .ok_or_else(|| upstream("节次矩阵的行不是数组"))?;
        if cells.len() != rooms.len() {
            return Err(upstream("节次矩阵的列数与教室数不一致"));
        }
        let mut parsed: Vec<i64> = Vec::with_capacity(cells.len());
        for cell in cells {
            let state = cell
                .as_i64()
                .filter(|state| matches!(state, 0 | 1))
                .ok_or_else(|| upstream("节次矩阵包含非 0/1 状态"))?;
            parsed.push(state);
        }
        matrix.push(parsed);
    }

    Ok(Building {
        id,
        name,
        rooms,
        matrix,
    })
}

fn parse_room(value: &Value) -> CliResult<Room> {
    let object = value
        .as_object()
        .ok_or_else(|| upstream("教室数据不是对象"))?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| upstream("教室名称缺失或为空"))?
        .to_owned();
    let capacity = match object.get("size") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => {
            if let Some(size) = number.as_i64() {
                if size > 0 {
                    Some(json!(size))
                } else if size == 0 {
                    None
                } else {
                    return Err(upstream("教室容量为负数"));
                }
            } else if let Some(size) = number.as_u64() {
                Some(json!(size))
            } else {
                return Err(upstream("教室容量不是整数"));
            }
        }
        Some(_) => return Err(upstream("教室容量类型不正确")),
    };
    let can_trust = match object.get("can_trust") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(upstream("教室可信标记不是布尔值")),
    };
    Ok(Room {
        name,
        capacity,
        can_trust,
    })
}

fn parse_decimal_id(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn parse_rfc3339_unix(text: &str) -> Option<i64> {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::parse(text, &Rfc3339)
        .ok()
        .map(|parsed| parsed.unix_timestamp())
}

fn beijing_date(unix_seconds: i64) -> Date {
    Date::from_days((unix_seconds + 8 * 3_600).div_euclid(86_400))
}

fn upstream(message: &str) -> CliError {
    CliError::new(
        5,
        "upstream",
        format!("公开空教室来源不可用：{message}"),
        "本次不会改查其他来源，也不会返回上次结果。",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Response, testing::Scripted};
    use serde_json::Map;

    const FIXTURE: &str =
        include_str!("../../tests/fixtures/contracts/academics/where_to_study_classrooms.json");
    // Beijing noon on 2026-12-12 (04:00 UTC the same day).
    const NOON: &str = "2026-12-12T04:00:00Z";

    fn unix(text: &str) -> i64 {
        parse_rfc3339_unix(text).expect("test timestamp parses")
    }

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("synthetic fixture parses")
    }

    fn payload(value: &Value) -> CliResult<Value> {
        classrooms_payload("04", value, unix(NOON))
    }

    fn shahe_mut(value: &mut Value) -> &mut Map<String, Value> {
        value["data"]["campus_info_map"]["沙河"]
            .as_object_mut()
            .expect("fixture campus")
    }

    fn building_mut(value: &mut Value) -> &mut Map<String, Value> {
        shahe_mut(value)["building_info_map"]["4"]
            .as_object_mut()
            .expect("fixture building")
    }

    fn assert_upstream(error: CliError) {
        assert_eq!(
            (error.code, error.kind),
            (5, "upstream"),
            "message: {}",
            error.message
        );
    }

    #[test]
    fn design_sample_yields_count_14_with_rooms_in_periods_1_and_3() {
        let result = payload(&fixture()).expect("design sample at Beijing noon");
        assert_eq!(result["campus"], json!("04"));
        assert_eq!(result["source"], json!("where_to_study"));
        assert_eq!(
            result["updated_at"],
            json!("2026-12-11T17:00:07.187Z"),
            "the upstream timestamp is preserved verbatim"
        );
        assert_eq!(result["estimated"], json!(false));
        assert_eq!(result["count"], json!(14));
        let periods = result["periods"].as_array().expect("14 periods");
        assert_eq!(periods.len(), 14);
        for (index, period) in periods.iter().enumerate() {
            assert_eq!(period["raw"], json!(""), "no fabricated campus raw text");
            if matches!(index, 0 | 2) {
                assert_eq!(
                    period["rooms"],
                    json!([{"name": "示例楼-101", "capacity": 36}]),
                    "period {} meta: {period}",
                    index + 1
                );
            } else {
                assert_eq!(
                    period["rooms"],
                    json!([]),
                    "period {} must be empty: {period}",
                    index + 1
                );
            }
        }
    }

    #[test]
    fn fetch_sends_one_anonymous_get_without_campus_material() {
        let mut transport = Scripted::default();
        transport.expected.push_back((
            "GET",
            PUBLIC_CLASSROOMS_URL.to_owned(),
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: FIXTURE.as_bytes().to_vec(),
            }),
        ));
        let result = fetch_classrooms(&mut transport, "04", &|| unix(NOON)).expect("public fetch");
        assert_eq!(result["count"], json!(14));
        assert_eq!(transport.calls.len(), 1, "exactly one public request");
        let call = &transport.calls[0];
        assert_eq!(call.method, "GET");
        assert_eq!(call.url, PUBLIC_CLASSROOMS_URL);
        assert!(
            call.headers.is_empty(),
            "no cookie/token/referer/custom header: {:?}",
            call.headers
        );
        assert!(call.body.is_empty(), "no request body");
    }

    #[test]
    fn fetch_http_and_business_errors_are_upstream_without_echoing_the_body() {
        let mut transport = Scripted::default();
        transport.expected.push_back((
            "GET",
            PUBLIC_CLASSROOMS_URL.to_owned(),
            Ok(Response {
                status: 500,
                headers: Vec::new(),
                body: b"SYNTHETIC-SECRET-BODY".to_vec(),
            }),
        ));
        let error = fetch_classrooms(&mut transport, "04", &|| unix(NOON)).expect_err("HTTP 500");
        assert!(!error.message.contains("SYNTHETIC-SECRET-BODY"));
        assert_upstream(error);

        let mut transport = Scripted::default();
        transport.expected.push_back((
            "GET",
            PUBLIC_CLASSROOMS_URL.to_owned(),
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: b"not json at all".to_vec(),
            }),
        ));
        let error =
            fetch_classrooms(&mut transport, "04", &|| unix(NOON)).expect_err("malformed JSON");
        assert!(!error.message.contains("not json"));
        assert_upstream(error);

        for mutate in [
            |value: &mut Value| value["code"] = json!(1),
            |value: &mut Value| value["code"] = json!("0"),
            |value: &mut Value| {
                value.as_object_mut().expect("top object").remove("code");
            },
            |value: &mut Value| {
                value.as_object_mut().expect("top object").remove("data");
            },
        ] {
            let mut value = fixture();
            mutate(&mut value);
            assert_upstream(payload(&value).expect_err("bad business shell"));
        }
    }

    #[test]
    fn fetch_propagates_a_transport_failure_as_a_network_error() {
        let mut transport = Scripted::default();
        transport.expected.push_back((
            "GET",
            PUBLIC_CLASSROOMS_URL.to_owned(),
            Err(CliError::new(4, "network", "connect failed", "")),
        ));
        let error =
            fetch_classrooms(&mut transport, "04", &|| unix(NOON)).expect_err("transport failure");
        assert_eq!((error.code, error.kind), (4, "network"));
        assert_eq!(transport.calls.len(), 1, "no retry, no second source");
    }

    #[test]
    fn wrong_matrix_shape_or_states_reject_the_whole_query() {
        // Wrong column count.
        let mut value = fixture();
        building_mut(&mut value)["class_matrix"][0] = json!([]);
        assert_upstream(payload(&value).expect_err("short row"));

        let mut value = fixture();
        building_mut(&mut value)["class_matrix"][0] = json!([0, 0]);
        assert_upstream(payload(&value).expect_err("long row"));

        // Wrong row count.
        let mut value = fixture();
        let rows = building_mut(&mut value)["class_matrix"]
            .as_array_mut()
            .expect("matrix");
        rows.pop();
        assert_upstream(payload(&value).expect_err("13 rows"));

        // Illegal states: other integers, booleans and strings.
        for cell in [json!(2), json!(-1), json!(true), json!("0"), json!(0.0)] {
            let mut value = fixture();
            building_mut(&mut value)["class_matrix"][0][0] = cell.clone();
            assert_upstream(payload(&value).expect_err("bad state {cell}"));
        }

        // Matrix not an array of arrays.
        let mut value = fixture();
        building_mut(&mut value)["class_matrix"] = json!([0, 1]);
        assert_upstream(payload(&value).expect_err("flat matrix"));
    }

    #[test]
    fn sparse_or_huge_room_ids_reject_without_keying_off_the_maximum() {
        let mut value = fixture();
        let rooms = building_mut(&mut value)["classroom_info_map"]
            .as_object_mut()
            .expect("rooms");
        let room = rooms.remove("0").expect("room 0");
        rooms.insert("1".to_owned(), room);
        assert_upstream(payload(&value).expect_err("gap at room 1"));

        let mut value = fixture();
        let rooms = building_mut(&mut value)["classroom_info_map"]
            .as_object_mut()
            .expect("rooms");
        let room = rooms.remove("0").expect("room 0");
        rooms.insert("999999999".to_owned(), room);
        assert_upstream(payload(&value).expect_err("huge sparse room id"));
    }

    #[test]
    fn room_id_is_the_matrix_column_not_iteration_order() {
        let mut value = fixture();
        let building = building_mut(&mut value);
        building["classroom_info_map"] = json!({
            "0": {"name": "甲", "size": 10, "can_trust": true},
            "1": {"name": "乙", "size": 20, "can_trust": true},
            "2": {"name": "丙", "size": 30, "can_trust": true},
        });
        building["class_matrix"] = json!(vec![vec![1, 1, 0]; 14]);
        let result = payload(&value).expect("column-addressed matrix");
        for period in result["periods"].as_array().expect("periods") {
            assert_eq!(
                period["rooms"],
                json!([{"name": "示例楼-丙", "capacity": 30}]),
                "only column 2 is free: {period}"
            );
        }
    }

    #[test]
    fn buildings_and_two_digit_room_ids_sort_numerically() {
        let mut value = fixture();
        let mut rooms = Map::new();
        for id in 0..=10u32 {
            rooms.insert(
                id.to_string(),
                json!({"name": format!("R{id}"), "size": 10 + id, "can_trust": true}),
            );
        }
        let building = building_mut(&mut value);
        building["classroom_info_map"] = Value::Object(rooms);
        building["class_matrix"] = json!(vec![vec![0; 11]; 14]);
        // A second building whose id (10) lexicographically precedes 4? No:
        // "10" < "4" as text, but numerically 4 < 10, so 示例楼 stays first.
        shahe_mut(&mut value)["building_info_map"]["10"] = json!({
            "name": "后楼",
            "classroom_info_map": {"0": {"name": "X1", "can_trust": true}},
            "class_matrix": vec![vec![0]; 14],
        });
        let result = payload(&value).expect("numeric ordering");
        let first_period_names: Vec<Value> = result["periods"][0]["rooms"]
            .as_array()
            .expect("rooms")
            .iter()
            .map(|room| room["name"].clone())
            .collect();
        let mut expected: Vec<Value> = (0..=10).map(|id| json!(format!("示例楼-R{id}"))).collect();
        expected.push(json!("后楼-X1"));
        assert_eq!(
            first_period_names, expected,
            "numeric, not lexicographic, ordering (2 before 10; building 4 before 10)"
        );
    }

    #[test]
    fn all_occupied_is_a_valid_empty_day_but_no_rooms_is_missing_data() {
        let mut value = fixture();
        building_mut(&mut value)["class_matrix"] = json!(vec![vec![1]; 14]);
        let result = payload(&value).expect("all busy is a real answer");
        assert_eq!(result["count"], json!(14));
        for period in result["periods"].as_array().expect("periods") {
            assert_eq!(period["rooms"], json!([]));
        }

        // An empty building (14 empty rows) contributes no rooms: missing.
        let mut value = fixture();
        let building = building_mut(&mut value);
        building["classroom_info_map"] = json!({});
        building["class_matrix"] = json!(vec![Vec::<i64>::new(); 14]);
        assert_upstream(payload(&value).expect_err("no rooms at all"));

        // Campus absent, building map absent, and empty building map.
        let mut value = fixture();
        value["data"]["campus_info_map"]
            .as_object_mut()
            .expect("campuses")
            .remove("沙河");
        assert_upstream(payload(&value).expect_err("missing campus"));

        let mut value = fixture();
        shahe_mut(&mut value).remove("building_info_map");
        assert_upstream(payload(&value).expect_err("missing buildings"));
    }

    #[test]
    fn capacity_zero_null_or_missing_is_unknown_other_values_are_errors() {
        for room in [
            json!({"name": "101", "size": 0, "can_trust": true}),
            json!({"name": "101", "can_trust": true}),
            json!({"name": "101", "size": null, "can_trust": true}),
        ] {
            let mut value = fixture();
            building_mut(&mut value)["classroom_info_map"]["0"] = room;
            let result = payload(&value).expect("unknown capacity is allowed");
            assert_eq!(
                result["periods"][0]["rooms"][0]["capacity"],
                Value::Null,
                "capacity must be null: {result}"
            );
        }
        for room in [
            json!({"name": "101", "size": -1, "can_trust": true}),
            json!({"name": "101", "size": "36", "can_trust": true}),
            json!({"name": "101", "size": 36.5, "can_trust": true}),
            json!({"name": "", "size": 36, "can_trust": true}),
            json!({"size": 36, "can_trust": true}),
            json!({"name": "101", "size": 36, "can_trust": "yes"}),
        ] {
            let mut value = fixture();
            building_mut(&mut value)["classroom_info_map"]["0"] = room.clone();
            assert_upstream(payload(&value).expect_err("bad room {room}"));
        }

        let mut value = fixture();
        building_mut(&mut value)["name"] = json!("  ");
        assert_upstream(payload(&value).expect_err("blank building name"));
    }

    #[test]
    fn estimated_marks_fallback_and_any_untrusted_room_in_the_selected_campus() {
        // Selected-campus fallback declared.
        let mut value = fixture();
        value["data"]["is_fallback"]["沙河"] = json!(true);
        assert_eq!(payload(&value).expect("fallback")["estimated"], json!(true));

        // Only the other campus fell back: no effect on 沙河.
        let mut value = fixture();
        value["data"]["is_fallback"] = json!({"沙河": false, "西土城": true});
        assert_eq!(
            payload(&value).expect("other campus fallback")["estimated"],
            json!(false)
        );

        // Empty fallback object (the upstream only writes failed campuses)
        // with every room trusted stays unestimated.
        let mut value = fixture();
        value["data"]["is_fallback"] = json!({});
        assert_eq!(
            payload(&value).expect("empty fallback object")["estimated"],
            json!(false)
        );

        // Any untrusted room, declared false or undeclared, is estimated.
        for room in [
            json!({"name": "101", "size": 36, "can_trust": false}),
            json!({"name": "101", "size": 36}),
        ] {
            let mut value = fixture();
            building_mut(&mut value)["classroom_info_map"]["0"] = room;
            assert_eq!(
                payload(&value).expect("untrusted room")["estimated"],
                json!(true)
            );
        }

        // The fallback field itself must be an object; a non-boolean
        // selected value is an upstream error, not a guess.
        let mut value = fixture();
        value["data"]["is_fallback"] = json!(true);
        assert_upstream(payload(&value).expect_err("fallback not an object"));

        let mut value = fixture();
        value["data"]["is_fallback"]["沙河"] = json!("yes");
        assert_upstream(payload(&value).expect_err("fallback value not boolean"));

        let mut value = fixture();
        value["data"]
            .as_object_mut()
            .expect("data")
            .remove("is_fallback");
        assert_upstream(payload(&value).expect_err("fallback field missing"));
    }

    #[test]
    fn beijing_today_is_decided_in_utc_plus_8_across_midnight_and_utc_dates() {
        // Fixture update_at is 2026-12-11T17:00Z = Beijing 2026-12-12 01:00.
        // Beijing 00:30 the same morning (still Dec 11 in UTC): accepted.
        let early = classrooms_payload("04", &fixture(), unix("2026-12-11T16:30:00Z"))
            .expect("same Beijing day just after midnight");
        assert_eq!(early["count"], json!(14));

        // Beijing 23:30 on Dec 11: the update is tomorrow in Beijing.
        assert_upstream(
            classrooms_payload("04", &fixture(), unix("2026-12-11T15:30:00Z"))
                .expect_err("update belongs to the next Beijing day"),
        );

        // Beijing noon Dec 12: UTC dates differ, Beijing dates agree.
        assert!(classrooms_payload("04", &fixture(), unix(NOON)).is_ok());

        // The next Beijing day makes the sample stale.
        assert_upstream(
            classrooms_payload("04", &fixture(), unix("2026-12-13T04:00:00Z"))
                .expect_err("stale next-day sample"),
        );
    }

    #[test]
    fn update_time_must_be_a_parseable_rfc3339_string_and_is_preserved() {
        // The same instant spelled with an explicit +08:00 offset.
        let mut value = fixture();
        value["data"]["update_at"] = json!("2026-12-12T01:00:07.187+08:00");
        let result = payload(&value).expect("offset spelling of the same instant");
        assert_eq!(result["updated_at"], json!("2026-12-12T01:00:07.187+08:00"));

        for update_at in [json!("not-a-time"), json!(123), json!(null), json!("")] {
            let mut value = fixture();
            value["data"]["update_at"] = update_at.clone();
            assert_upstream(payload(&value).expect_err("bad update_at {update_at}"));
        }
        let mut value = fixture();
        value["data"]
            .as_object_mut()
            .expect("data")
            .remove("update_at");
        assert_upstream(payload(&value).expect_err("missing update_at"));
    }

    #[test]
    fn the_other_campus_is_selected_from_the_same_response() {
        let mut value = fixture();
        value["data"]["campus_info_map"]["西土城"] = json!({
            "name": "西土城",
            "building_info_map": {
                "1": {
                    "name": "西土楼",
                    "classroom_info_map": {"0": {"name": "201", "can_trust": true}},
                    "class_matrix": vec![vec![0]; 14],
                }
            },
        });
        value["data"]["is_fallback"]["西土城"] = json!(true);
        let result = classrooms_payload("01", &value, unix(NOON)).expect("西土城 selection");
        assert_eq!(result["campus"], json!("01"));
        assert_eq!(result["estimated"], json!(true));
        assert_eq!(result["count"], json!(14));
        assert_eq!(
            result["periods"][13]["rooms"],
            json!([{"name": "西土楼-201", "capacity": null}]),
            "missing size is an unknown capacity"
        );
        // The 沙河 answer from the same bytes is unaffected by 西土城.
        let shahe = payload(&value).expect("沙河 selection");
        assert_eq!(shahe["estimated"], json!(false));
    }

    #[test]
    fn invalid_campus_is_usage_before_any_parsing() {
        let error = classrooms_payload("99", &fixture(), unix(NOON)).expect_err("bad campus");
        assert_eq!((error.code, error.kind), (2, "usage"));
    }
}
