//! Twitch account access. Keep tokens in memory and separate from playback credentials.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
const VALIDATE_URL: &str = "https://id.twitch.tv/oauth2/validate";
const SCOPES: [&str; 2] = ["user:read:follows", "user:write:chat"];
const VALIDATE_INTERVAL: Duration = Duration::from_secs(3600);
const BAD_RESPONSE: &str = "Twitch returned an unreadable response.";
pub const SIGN_IN_AGAIN: &str = "Your Twitch session ended. Sign in again.";

pub fn client_id() -> Option<String> {
    std::env::var("RUSTICH_TWITCH_CLIENT_ID")
        .ok()
        .as_deref()
        .and_then(valid_client_id)
        .or_else(|| option_env!("RUSTICH_TWITCH_CLIENT_ID").and_then(valid_client_id))
        .map(str::to_owned)
}

fn valid_client_id(id: &str) -> Option<&str> {
    let id = id.trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

#[derive(Clone)]
pub struct Account {
    pub login: String,
    session: Arc<Session>,
}

pub struct Device {
    pub code: String,
    pub url: String,
    secret: String,
    expires: Instant,
    interval: Duration,
}

pub struct Channel {
    pub login: String,
    /// `None` when Twitch does not recognize the channel name.
    pub live: Option<bool>,
    pub followed: bool,
}

struct Tokens {
    access: String,
    refresh: String,
    validated: Option<Instant>,
}

struct Session {
    client_id: String,
    user_id: String,
    agent: ureq::Agent,
    tokens: Mutex<Tokens>,
    _maintenance: mpsc::Sender<()>,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .redirects(0)
        .build()
}

// Do not surface raw request errors or response bodies: either may contain credentials.
enum RequestError {
    Status(u16),
    Network,
    Invalid,
}

impl RequestError {
    fn message(self) -> String {
        match self {
            Self::Status(401) => SIGN_IN_AGAIN.into(),
            Self::Status(429) => "Too many requests to Twitch. Try again in a moment.".into(),
            Self::Status(code) => format!("Twitch rejected the request ({code})."),
            Self::Network => "Could not reach Twitch. Try again in a moment.".into(),
            Self::Invalid => BAD_RESPONSE.into(),
        }
    }
}

fn response(result: Result<ureq::Response, ureq::Error>) -> Result<Value, RequestError> {
    let res = match result {
        Ok(res) => res,
        Err(ureq::Error::Status(code, _)) => return Err(RequestError::Status(code)),
        Err(_) => return Err(RequestError::Network),
    };
    if !(200..300).contains(&res.status()) {
        return Err(RequestError::Status(res.status()));
    }
    read_json(res).ok_or(RequestError::Invalid)
}

fn read_json(res: ureq::Response) -> Option<Value> {
    serde_json::from_str(&res.into_string().ok()?).ok()
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BAD_RESPONSE.into())
}

impl Tokens {
    fn parse(value: &Value) -> Result<Self, String> {
        let access = field(value, "access_token")?;
        if !access.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(BAD_RESPONSE.into());
        }
        Ok(Self {
            access: access.into(),
            refresh: field(value, "refresh_token")?.into(),
            validated: None,
        })
    }
}

pub fn begin(client_id: &str) -> Result<Device, String> {
    let client_id = valid_client_id(client_id).ok_or("Set a valid Twitch app client ID first.")?;
    let value = response(
        agent()
            .post("https://id.twitch.tv/oauth2/device")
            .send_form(&[("client_id", client_id), ("scopes", &SCOPES.join(" "))]),
    )
    .map_err(RequestError::message)?;
    let code = field(&value, "user_code")?;
    if !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(BAD_RESPONSE.into());
    }
    let expires = Instant::now()
        .checked_add(Duration::from_secs(
            value["expires_in"].as_u64().ok_or(BAD_RESPONSE)?,
        ))
        .ok_or(BAD_RESPONSE)?;
    let interval = Duration::from_secs(value["interval"].as_u64().ok_or(BAD_RESPONSE)?.max(1));
    Ok(Device {
        code: code.into(),
        // Build a Twitch-only URL rather than opening one from the response.
        url: format!("https://www.twitch.tv/activate?public=true&device-code={code}"),
        secret: field(&value, "device_code")?.into(),
        expires,
        interval,
    })
}

pub fn finish(
    client_id: &str,
    device: Device,
    cancelled: impl Fn() -> bool,
) -> Result<Account, String> {
    let client_id = valid_client_id(client_id).ok_or("Set a valid Twitch app client ID first.")?;
    let agent = agent();
    let scopes = SCOPES.join(" ");
    let mut interval = device.interval;
    let mut wait = interval;
    let tokens = loop {
        let start = Instant::now();
        loop {
            if cancelled() {
                return Err("Twitch sign-in cancelled.".into());
            }
            if Instant::now() >= device.expires {
                return Err("The Twitch sign-in code expired. Start again.".into());
            }
            let remaining = wait.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(200)));
        }
        let result = agent.post(TOKEN_URL).send_form(&[
            ("client_id", client_id),
            ("scopes", &scopes),
            ("device_code", &device.secret),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ]);
        match result {
            Err(ureq::Error::Status(400, res)) => {
                let answer = read_json(res).ok_or(BAD_RESPONSE)?;
                match answer["message"]
                    .as_str()
                    .or_else(|| answer["error"].as_str())
                {
                    Some("authorization_pending") => (),
                    Some("slow_down") => interval = interval.saturating_add(Duration::from_secs(5)),
                    Some("access_denied") => return Err("Twitch sign-in was not approved.".into()),
                    Some("expired_token" | "invalid device code") => {
                        return Err("The Twitch sign-in code expired. Start again.".into());
                    }
                    _ => return Err(RequestError::Status(400).message()),
                }
            }
            Err(ureq::Error::Status(429, _)) => {
                interval = interval.saturating_add(Duration::from_secs(5));
            }
            other => break Tokens::parse(&response(other).map_err(RequestError::message)?)?,
        }
        wait = interval;
    };
    if cancelled() {
        return Err("Twitch sign-in cancelled.".into());
    }
    let identity = validate(&agent, &tokens.access).map_err(RequestError::message)?;
    check_identity(&identity, client_id, None)?;
    let login = field(&identity, "login")?.into();
    let (keep_alive, stop) = mpsc::channel();
    let session = Arc::new(Session {
        client_id: client_id.into(),
        user_id: field(&identity, "user_id")?.into(),
        agent,
        tokens: Mutex::new(Tokens {
            validated: Some(Instant::now()),
            ..tokens
        }),
        _maintenance: keep_alive,
    });
    let weak = Arc::downgrade(&session);
    std::thread::Builder::new()
        .name("twitch-account".into())
        .spawn(move || {
            while stop.recv_timeout(VALIDATE_INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout) {
                let Some(session) = weak.upgrade() else { break };
                let _ = session.token(None);
            }
        })
        .map_err(|_| "Could not start the Twitch account session.")?;
    Ok(Account { login, session })
}

fn validate(agent: &ureq::Agent, token: &str) -> Result<Value, RequestError> {
    response(
        agent
            .get(VALIDATE_URL)
            .set("Authorization", &format!("OAuth {token}"))
            .call(),
    )
}

fn check_identity(value: &Value, client_id: &str, user_id: Option<&str>) -> Result<(), String> {
    if value["client_id"].as_str() != Some(client_id)
        || user_id.is_some_and(|id| value["user_id"].as_str() != Some(id))
    {
        return Err(SIGN_IN_AGAIN.into());
    }
    let scopes = value["scopes"].as_array().ok_or(BAD_RESPONSE)?;
    if !SCOPES
        .iter()
        .all(|scope| scopes.iter().any(|got| got.as_str() == Some(scope)))
    {
        return Err("Twitch did not grant access to follows and chat. Sign in again.".into());
    }
    Ok(())
}

impl Session {
    fn refresh(&self, tokens: &mut Tokens) -> Result<(), String> {
        if tokens.refresh.is_empty() {
            return Err(SIGN_IN_AGAIN.into());
        }
        match response(self.agent.post(TOKEN_URL).send_form(&[
            ("client_id", &self.client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
        ])) {
            Ok(value) => *tokens = Tokens::parse(&value)?,
            Err(RequestError::Status(400 | 401)) => {
                tokens.refresh.clear();
                tokens.access.clear();
                return Err(SIGN_IN_AGAIN.into());
            }
            Err(error) => return Err(error.message()),
        }
        Ok(())
    }

    fn token(&self, rejected: Option<&str>) -> Result<String, String> {
        // Public device refresh tokens can only be used once. Serialize rotation.
        let mut tokens = self.tokens.lock().map_err(|_| SIGN_IN_AGAIN)?;
        if tokens.access.is_empty() {
            return Err(SIGN_IN_AGAIN.into());
        }
        let refresh = rejected == Some(tokens.access.as_str());
        if refresh {
            self.refresh(&mut tokens)?;
        }
        if tokens
            .validated
            .is_none_or(|last| last.elapsed() >= VALIDATE_INTERVAL)
        {
            let identity = match validate(&self.agent, &tokens.access) {
                Err(RequestError::Status(401)) if !refresh => {
                    self.refresh(&mut tokens)?;
                    validate(&self.agent, &tokens.access)
                }
                other => other,
            }
            .map_err(RequestError::message)?;
            check_identity(&identity, &self.client_id, Some(&self.user_id))?;
            tokens.validated = Some(Instant::now());
        }
        Ok(tokens.access.clone())
    }

    fn helix(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value, String> {
        let url = format!("https://api.twitch.tv/helix/{path}");
        let call = |access: &str| {
            let mut req = self
                .agent
                .request(if body.is_some() { "POST" } else { "GET" }, &url)
                .set("Client-Id", &self.client_id)
                .set("Authorization", &format!("Bearer {access}"));
            for &(key, value) in query {
                req = req.query(key, value);
            }
            response(match &body {
                Some(value) => req
                    .set("Content-Type", "application/json")
                    .send_string(&value.to_string()),
                None => req.call(),
            })
        };
        let access = self.token(None)?;
        match call(&access) {
            // Retry only an explicit authorization rejection, not a timeout after a send.
            Err(RequestError::Status(401)) => call(&self.token(Some(&access))?),
            other => other,
        }
        .map_err(RequestError::message)
    }
}

fn data(value: &Value) -> Result<&[Value], String> {
    value["data"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| BAD_RESPONSE.into())
}

fn mark_offline_favorites(
    channels: &mut BTreeMap<String, Channel>,
    users: &Value,
) -> Result<(), String> {
    for row in data(users)? {
        let login = login_name(field(row, "login")?).ok_or(BAD_RESPONSE)?;
        if let Some(channel) = channels.get_mut(&login) {
            channel.live.get_or_insert(false);
        }
    }
    Ok(())
}

/// Channels that were known offline before this check and are live now. A
/// channel seen for the first time is only remembered, not announced.
pub fn went_live(previous: &HashMap<String, bool>, channels: &[Channel]) -> Vec<String> {
    channels
        .iter()
        .filter(|channel| {
            channel.live == Some(true) && previous.get(&channel.login) == Some(&false)
        })
        .map(|channel| channel.login.clone())
        .collect()
}

fn login_name(input: &str) -> Option<String> {
    let input = input.trim();
    (!input.is_empty()
        && input.len() <= 25
        && input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then(|| input.to_ascii_lowercase())
}

impl Account {
    pub fn channels(&self, favorites: &[String]) -> Result<Vec<Channel>, String> {
        let mut channels = BTreeMap::new();
        let mut cursors = HashSet::new();
        let mut after = String::new();
        loop {
            let mut query = vec![("user_id", self.session.user_id.as_str()), ("first", "100")];
            if !after.is_empty() {
                query.push(("after", &after));
            }
            let page = self.session.helix("channels/followed", &query, None)?;
            for row in data(&page)? {
                let login = login_name(field(row, "broadcaster_login")?).ok_or(BAD_RESPONSE)?;
                channels.insert(
                    login.clone(),
                    Channel {
                        login,
                        live: Some(false),
                        followed: true,
                    },
                );
            }
            let Some(next) = page["pagination"]["cursor"]
                .as_str()
                .filter(|s| !s.is_empty())
            else {
                break;
            };
            if !cursors.insert(next.to_owned()) {
                return Err(BAD_RESPONSE.into());
            }
            after = next.into();
        }
        for name in favorites {
            let login = login_name(name).unwrap_or_else(|| name.trim().to_ascii_lowercase());
            if !login.is_empty() {
                channels.entry(login.clone()).or_insert(Channel {
                    login,
                    live: None,
                    followed: false,
                });
            }
        }
        let names: Vec<_> = channels
            .keys()
            .filter(|name| login_name(name).is_some())
            .cloned()
            .collect();
        for batch in names.chunks(100) {
            let mut query = vec![("first", "100"), ("type", "live")];
            query.extend(batch.iter().map(|name| ("user_login", name.as_str())));
            let streams = self.session.helix("streams", &query, None)?;
            for row in data(&streams)? {
                let login = field(row, "user_login")?.to_ascii_lowercase();
                if let Some(channel) = channels.get_mut(&login) {
                    channel.live = Some(true);
                }
            }
        }
        // Streams only returns live channels. Check unmatched favorites against
        // Users before calling them offline.
        let unchecked: Vec<_> = names
            .into_iter()
            .filter(|name| channels[name].live.is_none())
            .collect();
        for batch in unchecked.chunks(100) {
            let query: Vec<_> = batch.iter().map(|name| ("login", name.as_str())).collect();
            let users = self.session.helix("users", &query, None)?;
            mark_offline_favorites(&mut channels, &users)?;
        }
        let mut channels: Vec<_> = channels.into_values().collect();
        channels.sort_by_key(|channel| std::cmp::Reverse(channel.live));
        Ok(channels)
    }

    pub fn send(&self, channel: &str, text: &str) -> Result<(), String> {
        let login = login_name(channel).ok_or("Enter a valid Twitch channel name.")?;
        let text = text.trim();
        if text.is_empty() || text.contains(['\r', '\n']) || text.chars().count() > 500 {
            return Err("Enter a chat message on one line, up to 500 characters.".into());
        }
        let users = self.session.helix("users", &[("login", &login)], None)?;
        let user = data(&users)?
            .first()
            .ok_or("Twitch could not find that channel.")?;
        let sent = self.session.helix(
            "chat/messages",
            &[],
            Some(json!({
                "broadcaster_id": field(user, "id")?,
                "sender_id": self.session.user_id,
                "message": text,
            })),
        )?;
        let row = data(&sent)?.first().ok_or(BAD_RESPONSE)?;
        match row["is_sent"].as_bool() {
            Some(true) => Ok(()),
            Some(false) => {
                Err("Twitch did not post the message. Check the channel's chat rules.".into())
            }
            None => Err(BAD_RESPONSE.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_found_favorites_are_marked_offline() {
        let mut channels = [("offline", None), ("missing", None), ("live", Some(true))]
            .into_iter()
            .map(|(login, live)| {
                (
                    login.to_owned(),
                    Channel {
                        login: login.to_owned(),
                        live,
                        followed: false,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let users = json!({"data": [{"login": "offline"}, {"login": "live"}]});
        mark_offline_favorites(&mut channels, &users).unwrap();
        assert_eq!(channels["offline"].live, Some(false));
        assert_eq!(channels["missing"].live, None);
        assert_eq!(channels["live"].live, Some(true));
    }

    #[test]
    fn only_channels_known_to_be_offline_go_live() {
        let channel = |login: &str, live: Option<bool>| Channel {
            login: login.to_owned(),
            live,
            followed: true,
        };
        let channels = [
            channel("was_offline", Some(true)),
            channel("was_live", Some(true)),
            channel("first_seen", Some(true)),
            channel("still_offline", Some(false)),
            channel("unknown", None),
        ];
        let previous = [
            ("was_offline".to_owned(), false),
            ("was_live".to_owned(), true),
            ("still_offline".to_owned(), false),
        ]
        .into_iter()
        .collect();
        assert_eq!(went_live(&previous, &channels), ["was_offline"]);
    }

    #[test]
    fn validates_channel_names_and_identity() {
        assert_eq!(
            login_name(" Some_Channel ").as_deref(),
            Some("some_channel")
        );
        assert!(login_name("some&user_login=other").is_none());
        let info = json!({"client_id": "app", "user_id": "123", "scopes": SCOPES});
        assert!(check_identity(&info, "app", Some("123")).is_ok());
        assert!(check_identity(&info, "app", Some("456")).is_err());
        let info = json!({"client_id": "app", "user_id": "123", "scopes": [SCOPES[0]]});
        assert!(check_identity(&info, "app", Some("123")).is_err());
    }
}
