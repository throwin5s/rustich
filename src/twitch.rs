//! Twitch's public GraphQL API is used to fetch a playback token, which is then
//! exchanged for an HLS playlist on `usher.ttvnw.net`. No authentication is
//! needed; an optional OAuth token (from a Twitch Turbo / subscribed account)
//! makes Twitch itself serve fewer ads.

use std::time::Duration;

use serde_json::{json, Value};

use crate::util::{attr, json_string_field, parse_attrs, percent_encode, request_id, resolve_url};

pub const UA: &str = crate::util::UA;

/// Twitch's public web client id.
const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
/// `PlaybackAccessToken` persisted query hash.
const TOKEN_HASH: &str = "ed230aa1e33e07eebb8928504583da78a5173989fadfb1ac94be06a04f3cdbe9";

/// One past broadcast from a channel's video list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vod {
    pub id: String,
    pub title: String,
    pub published_at: String,
    pub duration_secs: u64,
    pub views: u64,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub label: String,
    pub bandwidth: u64,
    pub height: Option<u32>,
    pub audio_only: bool,
    pub url: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quality {
    /// Starts at 720p and steps up or down by what playback says: a rebuffer
    /// is the picture that could not keep up.
    Auto,
    Best,
    P1080,
    P720,
    P480,
    P360,
    AudioOnly,
}

impl Quality {
    pub const ALL: [Quality; 7] = [
        Quality::Auto,
        Quality::Best,
        Quality::P1080,
        Quality::P720,
        Quality::P480,
        Quality::P360,
        Quality::AudioOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Auto => "Auto",
            Quality::Best => "Best",
            Quality::P1080 => "1080p",
            Quality::P720 => "720p",
            Quality::P480 => "480p",
            Quality::P360 => "360p",
            Quality::AudioOnly => "Audio only",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Auto => "auto",
            Quality::Best => "best",
            Quality::P1080 => "1080",
            Quality::P720 => "720",
            Quality::P480 => "480",
            Quality::P360 => "360",
            Quality::AudioOnly => "audio",
        }
    }

    pub fn parse(s: &str) -> Quality {
        match s {
            "auto" => Quality::Auto,
            "1080" => Quality::P1080,
            "720" => Quality::P720,
            "480" => Quality::P480,
            "360" => Quality::P360,
            "audio" => Quality::AudioOnly,
            _ => Quality::Best,
        }
    }

    fn target_height(self) -> Option<u32> {
        match self {
            // Auto starts where most connections are comfortable; the player's
            // own throughput measurement moves it from there.
            Quality::Auto => Some(720),
            Quality::P1080 => Some(1080),
            Quality::P720 => Some(720),
            Quality::P480 => Some(480),
            Quality::P360 => Some(360),
            _ => None,
        }
    }

    /// The height this preference asks for. Audio only asks for no picture at
    /// all, which a multi view must not step down into something else.
    pub fn height(self) -> u32 {
        match self {
            Quality::AudioOnly => 0,
            other => other.target_height().unwrap_or(1080),
        }
    }

    /// Index of the variant to play for this preference.
    pub fn pick(self, variants: &[Variant]) -> Option<usize> {
        if variants.is_empty() {
            return None;
        }
        if self == Quality::AudioOnly {
            return variants
                .iter()
                .position(|v| v.audio_only)
                .or(Some(0));
        }

        let target = self.target_height();
        let mut best: Option<(usize, u64)> = None;
        for (i, v) in variants.iter().enumerate() {
            if v.audio_only {
                continue;
            }
            let fits = match (target, v.height) {
                (None, _) => true,
                (Some(t), Some(h)) => h <= t,
                (Some(_), None) => false,
            };
            if !fits {
                continue;
            }
            if best.map(|(_, bw)| v.bandwidth > bw).unwrap_or(true) {
                best = Some((i, v.bandwidth));
            }
        }

        if let Some((index, _)) = best {
            return Some(index);
        }

        // Nothing at or below the requested height: use the smallest stream there is.
        variants
            .iter()
            .enumerate()
            .filter(|(_, variant)| !variant.audio_only)
            .min_by_key(|(_, variant)| (variant.height.unwrap_or(u32::MAX), variant.bandwidth))
            .map(|(index, _)| index)
            .or(Some(0))
    }
}

fn describe(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, response) => {
            let body = response.into_string().unwrap_or_default();
            let body = body.trim();
            if body.is_empty() {
                format!("Twitch answered HTTP {code}")
            } else {
                format!("Twitch answered HTTP {code}: {}", shorten(body, 200))
            }
        }
        ureq::Error::Transport(t) => format!("network error: {t}"),
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent(UA)
        .build()
}

/// Resolves a live channel into its playable HLS variants.
pub fn resolve(channel: &str, auth_token: Option<&str>) -> Result<Vec<Variant>, String> {
    let channel = channel.to_lowercase();
    let agent = agent();

    let body = format!(
        concat!(
            r#"{{"operationName":"PlaybackAccessToken","#,
            r#""extensions":{{"persistedQuery":{{"version":1,"sha256Hash":"{}"}}}},"#,
            r#""variables":{{"isLive":true,"login":"{}","isVod":false,"vodID":"","#,
            r#""playerType":"embed","platform":"site"}}}}"#
        ),
        TOKEN_HASH, channel
    );

    let mut req = agent
        .post("https://gql.twitch.tv/gql")
        .set("Client-ID", CLIENT_ID)
        .set("Content-Type", "application/json")
        .set("Origin", "https://www.twitch.tv")
        .set("Referer", "https://www.twitch.tv/");

    if let Some(token) = auth_token {
        let token = token.trim().trim_start_matches("OAuth ").trim();
        if !token.is_empty() {
            req = req.set("Authorization", &format!("OAuth {token}"));
        }
    }

    let response = req.send_string(&body).map_err(describe)?;
    let text = response
        .into_string()
        .map_err(|e| format!("could not read Twitch's answer: {e}"))?;

    if text.contains("\"errors\"") {
        if let Some(message) = json_string_field(&text, "message") {
            return Err(format!("Twitch: {message}"));
        }
    }

    let signature = json_string_field(&text, "signature").ok_or_else(|| {
        if text.contains("\"streamPlaybackAccessToken\":null") || text.contains("\"token\":null") {
            "the channel is offline".to_string()
        } else {
            format!("no playback token from Twitch: {}", shorten(&text, 200))
        }
    })?;
    let token = json_string_field(&text, "value")
        .ok_or_else(|| format!("no playback token from Twitch: {}", shorten(&text, 200)))?;

    let url = format!(
        concat!(
            "https://usher.ttvnw.net/api/v2/channel/hls/{}.m3u8",
            "?platform=web&p={}&allow_source=true&allow_audio_only=true",
            "&playlist_include_framerate=true&multigroup_video=true",
            "&supported_codecs=h264&fast_bread=true&sig={}&token={}"
        ),
        channel,
        request_id(),
        percent_encode(&signature),
        percent_encode(&token)
    );

    let response = match agent
        .get(&url)
        .set("Referer", "https://player.twitch.tv/")
        .set("Origin", "https://player.twitch.tv")
        .call()
    {
        Ok(response) => response,
        // Twitch answers 404 for a channel that is not broadcasting.
        Err(ureq::Error::Status(404, _)) => {
            return Err("the channel is offline".to_string());
        }
        Err(err) => return Err(describe(err)),
    };
    let master = response
        .into_string()
        .map_err(|e| format!("could not read the stream playlist: {e}"))?;

    let variants = parse_master(&master, &url);
    if variants.is_empty() {
        return Err("this channel has no playable stream right now".to_string());
    }
    Ok(variants)
}

fn gql_post(agent: &ureq::Agent, body: &str, auth_token: Option<&str>) -> Result<String, String> {
    let mut req = agent
        .post("https://gql.twitch.tv/gql")
        .set("Client-ID", CLIENT_ID)
        .set("Content-Type", "application/json")
        .set("Origin", "https://www.twitch.tv")
        .set("Referer", "https://www.twitch.tv/");

    if let Some(token) = auth_token {
        let token = token.trim().trim_start_matches("OAuth ").trim();
        if !token.is_empty() {
            req = req.set("Authorization", &format!("OAuth {token}"));
        }
    }

    let response = req.send_string(body).map_err(describe)?;
    response
        .into_string()
        .map_err(|e| format!("could not read Twitch's answer: {e}"))
}

/// Lists a channel's recent past broadcasts, newest first.
pub fn vods(channel: &str, auth_token: Option<&str>) -> Result<Vec<Vod>, String> {
    let channel = channel.to_lowercase();
    let agent = agent();
    let query = r#"query($login: String!) { user(login: $login) { videos(first: 20, type: ARCHIVE, sort: TIME) { edges { node { id title publishedAt lengthSeconds viewCount } } } } }"#;
    let body = json!({"query": query, "variables": {"login": channel}}).to_string();
    let text = gql_post(&agent, &body, auth_token)?;
    parse_vods(&text)
}

fn parse_vods(text: &str) -> Result<Vec<Vod>, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|_| "Twitch returned an unreadable video list.".to_string())?;
    if let Some(message) = value["errors"]
        .as_array()
        .and_then(|errors| errors.first())
        .and_then(|error| error["message"].as_str())
    {
        return Err(format!("Twitch: {message}"));
    }
    if value["data"]["user"].is_null() {
        return Err("Twitch could not find that channel.".to_string());
    }
    let edges = value["data"]["user"]["videos"]["edges"]
        .as_array()
        .ok_or_else(|| "Twitch returned an unreadable video list.".to_string())?;
    Ok(edges.iter().filter_map(vod_from_node).collect())
}

fn vod_from_node(edge: &Value) -> Option<Vod> {
    let node = &edge["node"];
    let id = node["id"].as_str()?.trim().to_string();
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let title = node["title"].as_str().unwrap_or("").trim().to_string();
    let title = if title.is_empty() {
        "Untitled broadcast".to_string()
    } else {
        title
    };
    let published_at = node["publishedAt"].as_str().unwrap_or("").to_string();
    let duration_secs = node["lengthSeconds"]
        .as_u64()
        .or_else(|| node["lengthSeconds"].as_f64().map(|v| v.max(0.0) as u64))
        .unwrap_or(0);
    let views = node["viewCount"].as_u64().unwrap_or(0);
    Some(Vod {
        id,
        title,
        published_at,
        duration_secs,
        views,
    })
}

/// Resolves one past broadcast into its playable HLS variants.
pub fn resolve_vod(vod_id: &str, auth_token: Option<&str>) -> Result<Vec<Variant>, String> {
    let vod_id = vod_id.trim();
    if vod_id.is_empty() || !vod_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("That does not look like a Twitch video id.".to_string());
    }
    let agent = agent();

    let body = format!(
        concat!(
            r#"{{"operationName":"PlaybackAccessToken","#,
            r#""extensions":{{"persistedQuery":{{"version":1,"sha256Hash":"{}"}}}},"#,
            r#""variables":{{"isLive":false,"login":"","isVod":true,"vodID":"{}","#,
            r#""playerType":"embed","platform":"site"}}}}"#
        ),
        TOKEN_HASH, vod_id
    );
    let text = gql_post(&agent, &body, auth_token)?;

    if text.contains("\"errors\"") {
        if let Some(message) = json_string_field(&text, "message") {
            return Err(format!("Twitch: {message}"));
        }
    }

    let (Some(signature), Some(token)) = (
        json_string_field(&text, "signature"),
        json_string_field(&text, "value"),
    ) else {
        if text.contains("\"videoPlaybackAccessToken\":null") || text.contains("\"token\":null") {
            return Err("this broadcast is not available".to_string());
        }
        return Err(format!(
            "no playback token from Twitch: {}",
            shorten(&text, 200)
        ));
    };
    if let Ok(parsed) = serde_json::from_str::<Value>(&token) {
        if parsed["authorization"]["forbidden"].as_bool() == Some(true) {
            return Err("this broadcast is not available".to_string());
        }
    }

    let url = build_vod_playlist_url(vod_id, &signature, &token);
    let response = match agent
        .get(&url)
        .set("Referer", "https://player.twitch.tv/")
        .set("Origin", "https://player.twitch.tv")
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::Status(404, _)) => {
            return Err("this broadcast is not available".to_string());
        }
        Err(err) => return Err(describe(err)),
    };
    let master = response
        .into_string()
        .map_err(|e| format!("could not read the video playlist: {e}"))?;

    let variants = parse_master(&master, &url);
    if variants.is_empty() {
        return Err("this broadcast has no playable video".to_string());
    }
    Ok(variants)
}

fn build_vod_playlist_url(vod_id: &str, signature: &str, token: &str) -> String {
    format!(
        concat!(
            "https://usher.ttvnw.net/vod/{}.m3u8",
            "?allow_source=true&allow_audio_only=true&allow_spectre=true",
            "&player_backend=mediaplayer&playlist_include_framerate=true",
            "&reassignments_supported=true&supported_codecs=h264",
            "&sig={}&token={}&p={}"
        ),
        vod_id,
        percent_encode(signature),
        percent_encode(token),
        request_id()
    )
}

fn parse_master(master: &str, base: &str) -> Vec<Variant> {
    let mut variants = Vec::new();
    let mut pending: Option<Vec<(String, String)>> = None;

    for raw in master.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(parse_attrs(rest));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some(attrs) = pending.take() else { continue };
        let url = resolve_url(base, line);

        let bandwidth = attr(&attrs, "BANDWIDTH")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let height = attr(&attrs, "RESOLUTION")
            .and_then(|v| v.split_once('x').map(|(_, h)| h.to_string()))
            .and_then(|h| h.parse::<u32>().ok());
        let fps = attr(&attrs, "FRAME-RATE").and_then(|v| v.parse::<f64>().ok());
        let stable_id = attr(&attrs, "STABLE-VARIANT-ID")
            .unwrap_or("")
            .to_lowercase();
        let audio_only = height.is_none() || stable_id.contains("audio");

        let label = if audio_only {
            "Audio only".to_string()
        } else if let Some(h) = height {
            match fps {
                Some(f) if f >= 50.0 => format!("{h}p{:.0}", f),
                Some(f) if f > 0.0 => format!("{h}p{:.0}", f),
                _ => format!("{h}p"),
            }
        } else {
            stable_id.clone()
        };

        variants.push(Variant {
            label,
            bandwidth,
            height,
            audio_only,
            url,
        });
    }

    variants.sort_by(|a, b| {
        a.audio_only
            .cmp(&b.audio_only)
            .then(b.bandwidth.cmp(&a.bandwidth))
    });
    variants
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"chunked\",NAME=\"1080p60\"\n\
#EXT-X-STREAM-INF:PROGRAM-ID=1,BANDWIDTH=6000000,RESOLUTION=1920x1080,FRAME-RATE=60.000,CODECS=\"avc1.4D402A,mp4a.40.2\",VIDEO=\"chunked\"\n\
https://video/1080.m3u8?token=1\n\
#EXT-X-STREAM-INF:PROGRAM-ID=1,BANDWIDTH=2000000,RESOLUTION=1280x720,FRAME-RATE=30.000\n\
https://video/720.m3u8?token=2\n\
#EXT-X-STREAM-INF:PROGRAM-ID=1,BANDWIDTH=160000,STABLE-VARIANT-ID=\"audio_only\"\n\
https://video/audio.m3u8?token=3\n";

    #[test]
    fn parses_master() {
        let v = parse_master(MASTER, "https://usher.ttvnw.net/api/v2/channel/hls/x.m3u8");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].label, "1080p60");
        assert_eq!(v[0].height, Some(1080));
        assert_eq!(v[1].label, "720p30");
        assert!(v[2].audio_only);
        assert_eq!(v[0].url, "https://video/1080.m3u8?token=1");
    }

    #[test]
    fn parses_vod_list() {
        let body = r#"{"data":{"user":{"videos":{"edges":[
            {"node":{"id":"2960555530","title":"Patch Notes","publishedAt":"2026-12-16T18:55:20Z","lengthSeconds":5436,"viewCount":289625}},
            {"node":{"id":"2955843011","title":"Charity stream","publishedAt":"2026-12-11T18:55:18Z","lengthSeconds":4287,"viewCount":31419}},
            {"node":{"id":"not-a-number","title":"Skip me","lengthSeconds":10}}
        ]}}}}"#;
        let vods = parse_vods(body).unwrap();
        assert_eq!(vods.len(), 2);
        assert_eq!(vods[0].id, "2960555530");
        assert_eq!(vods[0].title, "Patch Notes");
        assert_eq!(vods[0].duration_secs, 5436);
        assert_eq!(vods[0].views, 289625);
        assert_eq!(vods[1].id, "2955843011");
    }

    #[test]
    fn vod_list_handles_missing_channel_and_empty_list() {
        assert!(parse_vods(r#"{"data":{"user":null}}"#)
            .unwrap_err()
            .contains("could not find"));
        assert!(parse_vods(r#"{"data":{"user":{"videos":{"edges":[]}}}}"#)
            .unwrap()
            .is_empty());
        assert!(parse_vods(r#"{"data":{"user":{"videos":null}}}"#).is_err());
    }

    #[test]
    fn vod_url_encodes_the_token() {
        let url = build_vod_playlist_url("123", "a+b", "t&c");
        assert!(url.starts_with("https://usher.ttvnw.net/vod/123.m3u8?"));
        assert!(url.contains("sig=a%2Bb"));
        assert!(url.contains("token=t%26c"));
    }

    #[test]
    fn picks() {
        let v = parse_master(MASTER, "https://usher.ttvnw.net/api/v2/channel/hls/x.m3u8");
        assert_eq!(Quality::Best.pick(&v), Some(0));
        assert_eq!(Quality::P720.pick(&v), Some(1));
        assert_eq!(Quality::P360.pick(&v), Some(1)); // best available below 360p
        assert_eq!(Quality::AudioOnly.pick(&v), Some(2));
    }
}
