//! Discord REST client plus the pure helpers the UI needs (permissions, channel order, message text).
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

pub const API: &str = "https://discord.com/api/v9";
pub const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
pub const UNAUTHORIZED: &str = "unauthorized";

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

pub struct Client {
    agent: ureq::Agent,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Self {
        Self { agent: agent(), token }
    }
    pub fn token(&self) -> &str {
        &self.token
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        self.call(path, None)
    }
    pub fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        self.call(path, Some(body))
    }
    fn call(&self, path: &str, body: Option<Value>) -> Result<Value, String> {
        let url = format!("{API}{path}");
        for _ in 0..3 {
            let res = match &body {
                None => self.agent.get(&url).header("Authorization", &self.token).header("User-Agent", UA).call(),
                Some(b) => self.agent.post(&url).header("Authorization", &self.token).header("User-Agent", UA).send_json(b),
            };
            let mut res = res.map_err(|e| e.to_string())?;
            let status = res.status().as_u16();
            let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            match status {
                200..=299 => return Ok(v),
                401 => return Err(UNAUTHORIZED.into()),
                429 => std::thread::sleep(Duration::from_secs_f64(v["retry_after"].as_f64().unwrap_or(1.0).clamp(0.1, 10.0))),
                _ => return Err(format!("{status}: {}", v["message"].as_str().unwrap_or("request failed"))),
            }
        }
        Err("Rate limited, try again".into())
    }
}

pub fn send_body(content: &str) -> Value {
    // nonce lets Discord dedupe if a send is retried
    let nonce = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64 - 1_420_070_400_000) << 22;
    json!({ "content": content, "nonce": nonce.to_string(), "tts": false })
}

// ---------- CDN + names ----------

pub fn guild_icon(g: &Value) -> String {
    match (g["id"].as_str(), g["icon"].as_str()) {
        (Some(id), Some(h)) => format!("https://cdn.discordapp.com/icons/{id}/{h}.png?size=96"),
        _ => String::new(),
    }
}

pub fn avatar(u: &Value) -> String {
    let id = u["id"].as_str().unwrap_or("0");
    match u["avatar"].as_str() {
        Some(h) => format!("https://cdn.discordapp.com/avatars/{id}/{h}.png?size=64"),
        None => format!("https://cdn.discordapp.com/embed/avatars/{}.png", id.parse::<u64>().map(|i| (i >> 22) % 6).unwrap_or(0)),
    }
}

pub fn display_name(u: &Value) -> String {
    u["global_name"].as_str().or(u["username"].as_str()).unwrap_or("Unknown").to_string()
}

pub fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().next()).take(3).collect()
}

pub fn dm_name(ch: &Value) -> String {
    if let Some(n) = ch["name"].as_str().filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    let names: Vec<String> = ch["recipients"].as_array().map(|r| r.iter().map(display_name).collect()).unwrap_or_default();
    if names.is_empty() { "Unknown".into() } else { names.join(", ") }
}

pub fn snowflake(v: &Value) -> u64 {
    v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}

// ---------- permissions ----------

pub const VIEW_CHANNEL: u64 = 1 << 10;
const ADMINISTRATOR: u64 = 1 << 3;

fn bits(v: &Value) -> u64 {
    v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()).unwrap_or(0)
}

/// Discord's documented permission order: @everyone role, member roles, then channel overwrites
/// (@everyone, roles combined, member).
pub fn can_view(ch: &Value, guild_id: &str, me: &str, my_roles: &[String], roles: &[Value], owner: bool) -> bool {
    if owner {
        return true;
    }
    let role = |id: &str| roles.iter().find(|r| r["id"] == id).map(|r| bits(&r["permissions"])).unwrap_or(0);
    let mut p = role(guild_id);
    for r in my_roles {
        p |= role(r);
    }
    if p & ADMINISTRATOR != 0 {
        return true;
    }
    let empty = vec![];
    let ows = ch["permission_overwrites"].as_array().unwrap_or(&empty);
    let ow = |id: &str| ows.iter().find(|o| o["id"] == id).map(|o| (bits(&o["allow"]), bits(&o["deny"])));
    if let Some((a, d)) = ow(guild_id) {
        p = (p & !d) | a;
    }
    let (mut allow, mut deny) = (0, 0);
    for r in my_roles {
        if let Some((a, d)) = ow(r) {
            allow |= a;
            deny |= d;
        }
    }
    p = (p & !deny) | allow;
    if let Some((a, d)) = ow(me) {
        p = (p & !d) | a;
    }
    p & VIEW_CHANNEL != 0
}

// ---------- channel list ----------

#[derive(Debug, Clone, PartialEq)]
pub struct ChanRow {
    pub id: String,
    pub name: String,
    /// 0 = category header, 1 = text, 2 = voice (shown, not openable)
    pub kind: i32,
}

pub fn channel_rows(chans: &[Value], visible: impl Fn(&Value) -> bool) -> Vec<ChanRow> {
    // shortcut: forum (15) and media (16) channels are hidden; they need a thread browser.
    let shown: Vec<&Value> = chans.iter().filter(|c| matches!(c["type"].as_u64(), Some(0 | 2 | 5 | 13)) && visible(c)).collect();
    let voice = |c: &Value| matches!(c["type"].as_u64(), Some(2 | 13));
    let key = |c: &&Value| (voice(c), c["position"].as_i64().unwrap_or(0), snowflake(&c["id"]));
    let row = |c: &Value| ChanRow {
        id: c["id"].as_str().unwrap_or("").into(),
        name: c["name"].as_str().unwrap_or("").into(),
        kind: if voice(c) { 2 } else { 1 },
    };
    let mut out = vec![];
    let mut top: Vec<&Value> = shown.iter().copied().filter(|c| c["parent_id"].is_null()).collect();
    top.sort_by_key(key);
    out.extend(top.into_iter().map(row));
    let mut cats: Vec<&Value> = chans.iter().filter(|c| c["type"] == 4).collect();
    cats.sort_by_key(|c| (c["position"].as_i64().unwrap_or(0), snowflake(&c["id"])));
    for cat in cats {
        let mut kids: Vec<&Value> = shown.iter().copied().filter(|c| c["parent_id"] == cat["id"]).collect();
        if kids.is_empty() {
            continue;
        }
        kids.sort_by_key(key);
        out.push(ChanRow { id: String::new(), name: cat["name"].as_str().unwrap_or("").to_uppercase(), kind: 0 });
        out.extend(kids.into_iter().map(row));
    }
    out
}

// ---------- message text ----------

/// `names` maps "#<channel id>" and "&<role id>" to names.
pub fn message_text(m: &Value, names: &HashMap<String, String>) -> String {
    let author = display_name(&m["author"]);
    let system = match m["type"].as_u64().unwrap_or(0) {
        0 | 19 | 20 | 23 => None,
        1 => Some("added someone to the group."),
        2 => Some("removed someone from the group."),
        3 => Some("started a call."),
        4 => Some("changed the channel name."),
        6 => Some("pinned a message."),
        7 => Some("joined the server."),
        8..=11 => Some("boosted the server!"),
        18 => Some("started a thread."),
        _ => Some("did something."),
    };
    if let Some(s) = system {
        return format!("{author} {s}");
    }
    let mut text = render_mentions(m["content"].as_str().unwrap_or(""), m, names);
    for marker in ["**", "__", "~~", "||"] {
        text = text.replace(marker, "");
    }
    if text.trim().is_empty() {
        if let Some(e) = m["embeds"].as_array().and_then(|e| e.first()) {
            text = e["title"].as_str().or(e["description"].as_str()).or(e["url"].as_str()).unwrap_or("").to_string();
        }
    }
    if let Some(s) = m["sticker_items"].as_array().and_then(|s| s.first()) {
        text = format!("{text}[{}]", s["name"].as_str().unwrap_or("sticker")).trim().to_string();
    }
    for a in m["attachments"].as_array().into_iter().flatten() {
        if !is_image(a) {
            text = format!("{text}\n📎 {}", a["filename"].as_str().unwrap_or("file")).trim().to_string();
        }
    }
    text
}

fn render_mentions(s: &str, m: &Value, names: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(j) = tail.find('>') else {
            out.push_str(tail);
            return out;
        };
        match mention(&tail[1..j], m, names) {
            Some(rep) => {
                out.push_str(&rep);
                rest = &tail[j + 1..];
            }
            None => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn mention(inner: &str, m: &Value, names: &HashMap<String, String>) -> Option<String> {
    if let Some(id) = inner.strip_prefix("@&") {
        return Some(format!("@{}", names.get(&format!("&{id}")).map(String::as_str).unwrap_or("role")));
    }
    if let Some(id) = inner.strip_prefix("@!").or(inner.strip_prefix('@')) {
        let user = m["mentions"].as_array().and_then(|a| a.iter().find(|u| u["id"] == id));
        return Some(format!("@{}", user.map(display_name).unwrap_or_else(|| "user".into())));
    }
    if let Some(id) = inner.strip_prefix('#') {
        return Some(format!("#{}", names.get(&format!("#{id}")).map(String::as_str).unwrap_or("channel")));
    }
    if let Some(t) = inner.strip_prefix("t:") {
        let secs: i64 = t.split(':').next()?.parse().ok()?;
        let dt = chrono::DateTime::from_timestamp(secs, 0)?.with_timezone(&chrono::Local);
        return Some(dt.format("%d.%m.%Y %H:%M").to_string());
    }
    if inner.starts_with("http") {
        return Some(inner.to_string());
    }
    let emoji = if inner.starts_with("a:") { &inner[1..] } else { inner };
    let mut parts = emoji.split(':');
    if let (Some(""), Some(name), Some(id), None) = (parts.next(), parts.next(), parts.next(), parts.next()) {
        if !name.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            return Some(format!(":{name}:"));
        }
    }
    None
}

pub fn is_image(a: &Value) -> bool {
    a["content_type"].as_str().is_some_and(|t| t.starts_with("image/")) && a["width"].as_u64().is_some()
}

/// First image attachment as (thumbnail url, height / width).
pub fn first_image(m: &Value) -> Option<(String, f32)> {
    let a = m["attachments"].as_array()?.iter().find(|a| is_image(a))?;
    let (w, h) = (a["width"].as_f64()? as f32, a["height"].as_f64()? as f32);
    let url = a["proxy_url"].as_str().or(a["url"].as_str())?;
    let sep = if url.contains('?') { '&' } else { '?' };
    let tw = 280.0f32.min(w);
    Some((format!("{url}{sep}format=png&width={}&height={}", tw as u32, (tw * h / w) as u32), h / w))
}

pub fn reactions(m: &Value) -> String {
    m["reactions"]
        .as_array()
        .map(|r| {
            r.iter()
                .map(|r| {
                    let e = &r["emoji"];
                    let name = if e["id"].is_null() { e["name"].as_str().unwrap_or("?").to_string() } else { format!(":{}:", e["name"].as_str().unwrap_or("")) };
                    format!("{name} {}", r["count"].as_u64().unwrap_or(1))
                })
                .collect::<Vec<_>>()
                .join("  ")
        })
        .unwrap_or_default()
}

pub fn time_label(ts: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(ts) else { return String::new() };
    let t = t.with_timezone(&chrono::Local);
    if t.date_naive() == chrono::Local::now().date_naive() { t.format("%H:%M").to_string() } else { t.format("%d.%m %H:%M").to_string() }
}

/// Same author within 7 minutes, no reply: Discord draws it under the previous header.
pub fn grouped(prev: Option<&Value>, m: &Value) -> bool {
    let Some(p) = prev else { return false };
    let ts = |v: &Value| chrono::DateTime::parse_from_rfc3339(v["timestamp"].as_str().unwrap_or("")).ok();
    let close = match (ts(p), ts(m)) {
        (Some(a), Some(b)) => (b - a).num_seconds().abs() < 420,
        _ => false,
    };
    close && p["author"]["id"] == m["author"]["id"] && m["type"].as_u64().unwrap_or(0) == 0 && matches!(p["type"].as_u64(), Some(0 | 19))
}

pub fn mentions_me(m: &Value, me: &str) -> bool {
    m["mention_everyone"] == true || m["mentions"].as_array().is_some_and(|a| a.iter().any(|u| u["id"] == me))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_permissions() {
        let roles = vec![json!({"id":"g","permissions":"1024"}), json!({"id":"mod","permissions":"0"}), json!({"id":"adm","permissions":"8"})];
        let open = json!({"permission_overwrites": []});
        let hidden = json!({"permission_overwrites": [{"id":"g","type":0,"allow":"0","deny":"1024"}]});
        let mod_only = json!({"permission_overwrites": [{"id":"g","type":0,"allow":"0","deny":"1024"},{"id":"mod","type":0,"allow":"1024","deny":"0"}]});
        let banned_me = json!({"permission_overwrites": [{"id":"me","type":1,"allow":"0","deny":"1024"}]});
        assert!(can_view(&open, "g", "me", &[], &roles, false));
        assert!(!can_view(&hidden, "g", "me", &[], &roles, false));
        assert!(can_view(&mod_only, "g", "me", &["mod".into()], &roles, false));
        assert!(!can_view(&mod_only, "g", "me", &[], &roles, false));
        assert!(!can_view(&banned_me, "g", "me", &["mod".into()], &roles, false));
        assert!(can_view(&hidden, "g", "me", &["adm".into()], &roles, false));
        assert!(can_view(&hidden, "g", "me", &[], &roles, true));
    }

    #[test]
    fn channel_order() {
        let chans = vec![
            json!({"id":"10","type":4,"name":"Text","position":1}),
            json!({"id":"11","type":4,"name":"Empty","position":2}),
            json!({"id":"1","type":0,"name":"b","position":2,"parent_id":"10"}),
            json!({"id":"2","type":2,"name":"vc","position":0,"parent_id":"10"}),
            json!({"id":"3","type":0,"name":"a","position":1,"parent_id":"10"}),
            json!({"id":"4","type":0,"name":"top","position":0,"parent_id":null}),
            json!({"id":"5","type":15,"name":"forum","position":0,"parent_id":"10"}),
        ];
        let names: Vec<(i32, String)> = channel_rows(&chans, |_| true).into_iter().map(|r| (r.kind, r.name)).collect();
        assert_eq!(names, vec![(1, "top".into()), (0, "TEXT".into()), (1, "a".into()), (1, "b".into()), (2, "vc".into())]);
    }

    #[test]
    fn text_rendering() {
        let mut names = HashMap::new();
        names.insert("#55".to_string(), "general".to_string());
        names.insert("&7".to_string(), "mods".to_string());
        let m = json!({"type":0,"author":{"id":"1","username":"a"},"content":"hi <@2> and <@!2> in <#55> <@&7> <:pog:123> <a:x:9> **bold** <nope> <https://x.y>",
            "mentions":[{"id":"2","username":"bob","global_name":"Bob"}],
            "attachments":[{"filename":"a.zip","content_type":"application/zip"}]});
        assert_eq!(message_text(&m, &names), "hi @Bob and @Bob in #general @mods :pog: :x: bold <nope> https://x.y\n📎 a.zip");
        let join = json!({"type":7,"author":{"id":"1","username":"neo"},"content":""});
        assert_eq!(message_text(&join, &names), "neo joined the server.");
    }

    #[test]
    fn grouping() {
        let a = json!({"type":0,"author":{"id":"1"},"timestamp":"2026-12-17T10:00:00+00:00"});
        let b = json!({"type":0,"author":{"id":"1"},"timestamp":"2026-12-17T10:03:00+00:00"});
        let c = json!({"type":0,"author":{"id":"1"},"timestamp":"2026-12-17T10:20:00+00:00"});
        let reply = json!({"type":19,"author":{"id":"1"},"timestamp":"2026-12-17T10:03:30+00:00"});
        assert!(grouped(Some(&a), &b));
        assert!(!grouped(Some(&b), &c));
        assert!(!grouped(Some(&a), &reply));
        assert!(!grouped(None, &a));
    }

    #[test]
    fn image_thumbs() {
        let m = json!({"attachments":[{"content_type":"image/png","width":1000,"height":500,"proxy_url":"https://media.discordapp.net/a.png?ex=1"}]});
        let (url, ratio) = first_image(&m).unwrap();
        assert_eq!(url, "https://media.discordapp.net/a.png?ex=1&format=png&width=280&height=140");
        assert_eq!(ratio, 0.5);
    }
}
