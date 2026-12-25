//! Group list (`getAllGroups`) & chunked anti-ban group metadata (`getGroupInfo`).
//!
//! References `ctdoteam1110/ctdozlite` and Zalo Web `/api/group/getlglist` + `/api/group/getmg-v2`.

use std::collections::HashMap;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::chat::{check_decrypted_error, ThreadInfo};
use crate::session::{obj, value_as_string, Session};

/// Max group IDs per `/api/group/getmg-v2` request to avoid Zalo server rejection & rate limits.
pub const GROUP_INFO_BATCH_SIZE: usize = 15;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupInfo {
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub total_member: usize,
    pub version: String,
    pub desc: String,
    #[serde(default)]
    pub member_ids: Vec<String>,
}

impl GroupInfo {
    pub fn into_thread_info(self) -> ThreadInfo {
        ThreadInfo {
            id: self.id,
            name: self.name,
            avatar: self.avatar,
            is_group: true,
            last_preview: String::new(),
            last_ts_ms: 0,
            meta_version: self.version,
            dob_md: String::new(),
        }
    }
}

/// Fetch all group IDs and their version strings (`group_id -> version`)
/// via `/api/group/getlg/v4`.
pub async fn get_all_groups(session: &Session) -> Result<HashMap<String, String>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let url = format!(
        "{}/api/group/getlg/v4?{}",
        session.domains.group,
        session.common_params()
    );
    let raw = session.get(&url).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;
    let root = resp.get("data").unwrap_or(&resp);
    if root.is_string() {
        bail!(
            "Không giải mã được danh sách nhóm (secret_key_len={})",
            session.session_key_bytes().len()
        );
    }
    let parsed = parse_all_groups_response(&resp);
    tracing::info!("get_all_groups (/api/group/getlg/v4) parsed {} groups", parsed.len());
    Ok(parsed)
}

/// Fetch detailed group metadata (`name`, `avatar`, `total_member`) via `/api/group/getmg-v2`.
///
/// Automatically chunks requests into batches of `GROUP_INFO_BATCH_SIZE` (15) with
/// anti-ban jittered pauses (`session.pacer.wait_batch()`) between batches.
pub async fn get_group_info(session: &Session, group_ids: &[String]) -> Result<Vec<GroupInfo>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    if group_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut results = Vec::with_capacity(group_ids.len());
    for (idx, chunk) in group_ids.chunks(GROUP_INFO_BATCH_SIZE).enumerate() {
        if idx > 0 {
            session.pacer.wait_batch().await;
        }
        let mut ver_map = Map::new();
        for gid in chunk {
            ver_map.insert(gid.clone(), json!(0));
        }
        let ver_map_str = serde_json::to_string(&ver_map)?;
        let body = obj(&[("gridVerMap", json!(ver_map_str))]);
        let enc = session.encoded_params(&body)?;
        let url = format!(
            "{}/api/group/getmg-v2?{}",
            session.domains.group,
            session.common_params()
        );
        let raw = session.post_form(&url, format!("params={enc}")).await?;
        let resp = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&resp)?;
        results.extend(parse_group_info_response(&resp));
    }

    Ok(results)
}

/// Diff `remote_versions` against locally cached `known_versions` and return only
/// group IDs that are new or whose version changed.
pub fn diff_changed_group_ids(
    remote_versions: &HashMap<String, String>,
    known_versions: &HashMap<String, String>,
) -> Vec<String> {
    let mut changed: Vec<String> = remote_versions
        .iter()
        .filter(|(gid, remote_ver)| {
            known_versions
                .get(*gid)
                .map(|local_ver| local_ver.is_empty() || local_ver != *remote_ver)
                .unwrap_or(true)
        })
        .map(|(gid, _)| gid.clone())
        .collect();
    changed.sort();
    changed
}

/// High-level anti-ban group sync: calls `getAllGroups`, skips unchanged cached groups,
/// and fetches `getGroupInfo` in paced chunks only for new/updated groups.
pub async fn sync_changed_groups(
    session: &Session,
    known_versions: &HashMap<String, String>,
) -> Result<(usize, Vec<GroupInfo>)> {
    let all = get_all_groups(session).await?;
    let total = all.len();
    let changed_ids = diff_changed_group_ids(&all, known_versions);
    if changed_ids.is_empty() {
        return Ok((total, Vec::new()));
    }
    let mut infos = get_group_info(session, &changed_ids).await?;
    for info in &mut infos {
        if info.version.is_empty() {
            if let Some(v) = all.get(&info.id) {
                info.version = v.clone();
            }
        }
    }
    Ok((total, infos))
}

pub fn parse_all_groups_response(resp: &Value) -> HashMap<String, String> {
    let root = resp.get("data").unwrap_or(resp);
    let mut out = HashMap::new();

    if let Some(map) = root
        .get("gridVerMap")
        .or_else(|| root.get("gridInfoMap"))
        .and_then(Value::as_object)
    {
        for (gid, ver) in map {
            let v = value_as_string(ver).unwrap_or_default();
            out.insert(gid.clone(), v);
        }
        return out;
    }

    // Some server versions return a flat array of group IDs
    if let Some(arr) = root.as_array() {
        for item in arr {
            if let Some(gid) = value_as_string(item) {
                out.insert(gid, String::new());
            }
        }
    }
    out
}

pub fn parse_group_info_response(resp: &Value) -> Vec<GroupInfo> {
    let root = resp.get("data").unwrap_or(resp);
    let Some(map) = root.get("gridInfoMap").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut groups = Vec::with_capacity(map.len());
    for (gid, info) in map {
        let name = info
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(gid)
            .to_string();
        let avatar = info
            .get("fullAvt")
            .or_else(|| info.get("avt"))
            .or_else(|| info.get("avatar"))
            .or_else(|| info.get("avatar_240"))
            .and_then(Value::as_str)
            .and_then(crate::chat::normalize_avatar_url);
        let total_member = info
            .get("totalMember")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .or_else(|| {
                info.get("memVerList")
                    .and_then(Value::as_array)
                    .map(Vec::len)
            })
            .unwrap_or(0);
        let version = info
            .get("version")
            .and_then(value_as_string)
            .unwrap_or_default();
        let desc = info
            .get("desc")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let mut member_ids: Vec<String> = Vec::new();
        let mut push_uid = |raw: &str| {
            let clean = raw.split('_').next().unwrap_or(raw).trim();
            if !clean.is_empty()
                && clean.bytes().all(|b| b.is_ascii_digit())
                && !member_ids.iter().any(|existing| existing == clean)
            {
                member_ids.push(clean.to_string());
            }
        };
        if let Some(arr) = info.get("memVerList").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = value_as_string(item) {
                    push_uid(&s);
                }
            }
        }
        if let Some(arr) = info.get("memberIds").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = value_as_string(item) {
                    push_uid(&s);
                }
            }
        }
        if let Some(arr) = info.get("currentMems").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = value_as_string(item) {
                    push_uid(&s);
                } else if let Some(s) = item
                    .get("id")
                    .or_else(|| item.get("uid"))
                    .and_then(value_as_string)
                {
                    push_uid(&s);
                }
            }
        }

        groups.push(GroupInfo {
            id: gid.clone(),
            name,
            avatar,
            total_member: total_member.max(member_ids.len()),
            version,
            desc,
            member_ids,
        });
    }
    groups
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollOption {
    pub option_id: i64,
    pub content: String,
    pub votes: i64,
    pub voted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollInfo {
    pub poll_id: i64,
    pub question: String,
    pub options: Vec<PollOption>,
    pub total_votes: i64,
    pub allow_multi_choices: bool,
    pub is_closed: bool,
}

/// Fetch live group poll details via `/api/poll/detail`.
pub async fn get_poll_detail(session: &Session, poll_id: i64) -> Result<PollInfo> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let body = obj(&[("poll_id", json!(poll_id)), ("imei", json!(session.imei))]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/poll/detail?{}&params={enc}",
        session.domains.group,
        session.common_params()
    );
    let raw = session.get(&url).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;
    Ok(parse_poll_detail_response(&resp, poll_id))
}

/// Vote on one or more options in a group poll via `POST /api/poll/vote`.
pub async fn vote_poll(session: &Session, poll_id: i64, option_ids: &[i64]) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let body = obj(&[
        ("poll_id", json!(poll_id)),
        ("option_ids", json!(option_ids)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/poll/vote?{}",
        session.domains.group,
        session.common_params()
    );
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;
    Ok(resp)
}

/// Create a new group poll via `POST /api/poll/create`.
pub async fn create_poll(
    session: &Session,
    group_id: &str,
    question: &str,
    options: &[String],
    allow_multi_choices: bool,
) -> Result<PollInfo> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    if question.trim().is_empty() || options.len() < 2 {
        bail!("Bình chọn cần câu hỏi và ít nhất 2 phương án");
    }
    let body = obj(&[
        ("group_id", json!(group_id)),
        ("question", json!(question.trim())),
        ("options", json!(options)),
        ("expired_time", json!(0)),
        ("pinAct", json!(false)),
        ("allow_multi_choices", json!(allow_multi_choices)),
        ("allow_add_new_option", json!(true)),
        ("hide_vote_preview", json!(false)),
        ("is_anonymous", json!(false)),
        ("poll_type", json!(0)),
        ("src", json!(1)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/poll/create?{}",
        session.domains.group,
        session.common_params()
    );
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;
    Ok(parse_poll_detail_response(&resp, 0))
}

pub fn parse_poll_detail_response(resp: &Value, fallback_poll_id: i64) -> PollInfo {
    let root = resp.get("data").unwrap_or(resp);
    let poll_id = root
        .get("poll_id")
        .or_else(|| root.get("pollId"))
        .and_then(Value::as_i64)
        .unwrap_or(fallback_poll_id);
    let question = root
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("Bình chọn nhóm")
        .to_string();
    let allow_multi_choices = root
        .get("allow_multi_choices")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let is_closed = root
        .get("expired_time")
        .and_then(Value::as_i64)
        .is_some_and(|exp| exp > 0 && exp < crate::session::unix_now() * 1000);

    let mut options = Vec::new();
    let mut total_votes = 0i64;
    if let Some(arr) = root.get("options").and_then(Value::as_array) {
        for opt in arr {
            let option_id = opt
                .get("option_id")
                .or_else(|| opt.get("id"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let content = opt
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let votes = opt
                .get("votes")
                .and_then(Value::as_i64)
                .or_else(|| opt.get("voters").and_then(Value::as_array).map(|a| a.len() as i64))
                .unwrap_or(0);
            let voted = opt.get("voted").and_then(Value::as_bool).unwrap_or(false);
            total_votes += votes;
            options.push(PollOption {
                option_id,
                content,
                votes,
                voted,
            });
        }
    }

    PollInfo {
        poll_id,
        question,
        options,
        total_votes,
        allow_multi_choices,
        is_closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_groups_grid_ver_map() {
        let resp = json!({
            "error_code": 0,
            "data": {
                "version": "170000",
                "gridVerMap": {
                    "g100": "12",
                    "g200": 34
                }
            }
        });
        let map = parse_all_groups_response(&resp);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("g100").map(String::as_str), Some("12"));
        assert_eq!(map.get("g200").map(String::as_str), Some("34"));
    }

    #[test]
    fn parses_group_info_map() {
        let resp = json!({
            "error_code": 0,
            "data": {
                "gridInfoMap": {
                    "g100": {
                        "name": "Team ZaloRust",
                        "fullAvt": "https://s120-ava-grp-talk.zadn.vn/g100.jpg",
                        "totalMember": 8,
                        "version": "12",
                        "desc": "Dev group",
                        "memVerList": ["111_0", "222_4", "111_2"],
                        "memberIds": ["333"]
                    }
                }
            }
        });
        let infos = parse_group_info_response(&resp);
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].id, "g100");
        assert_eq!(infos[0].name, "Team ZaloRust");
        assert_eq!(infos[0].total_member, 8);
        assert_eq!(infos[0].version, "12");
        assert_eq!(infos[0].member_ids, vec!["111", "222", "333"]);
    }

    #[test]
    fn diffs_only_new_or_changed_groups() {
        let mut remote = HashMap::new();
        remote.insert("g1".into(), "v1".into());
        remote.insert("g2".into(), "v2".into());
        remote.insert("g3".into(), "v1".into());

        let mut known = HashMap::new();
        known.insert("g1".into(), "v1".into());
        known.insert("g2".into(), "v1".into());

        let changed = diff_changed_group_ids(&remote, &known);
        assert_eq!(changed, vec!["g2".to_string(), "g3".to_string()]);
    }

    #[test]
    fn parses_poll_detail_response() {
        let resp = json!({
            "error_code": 0,
            "data": {
                "poll_id": 998877,
                "question": "Trưa nay ăn gì?",
                "allow_multi_choices": true,
                "expired_time": 0,
                "options": [
                    { "option_id": 1, "content": "Phở bò", "votes": 3, "voted": true },
                    { "option_id": 2, "content": "Cơm tấm", "voters": ["u1", "u2"], "voted": false }
                ]
            }
        });
        let info = parse_poll_detail_response(&resp, 0);
        assert_eq!(info.poll_id, 998877);
        assert_eq!(info.question, "Trưa nay ăn gì?");
        assert!(info.allow_multi_choices);
        assert!(!info.is_closed);
        assert_eq!(info.total_votes, 5);
        assert_eq!(info.options.len(), 2);
        assert!(info.options[0].voted);
        assert_eq!(info.options[1].votes, 2);
    }
}
