//! Client HTTP authentifié pour le système social Nexus (amis, présence, groupes, messagerie).
//!
//! Le jeton Azuriom est lu côté Rust dans `AccountStore` (coffre-fort système) et envoyé
//! directement au panel dans `Authorization: Bearer <jeton>` + `X-Social-Site: <site_url>` :
//! l'interface web ne manipule jamais le jeton pour ces appels.

use crate::config::PanelClient;
use crate::error::{LauncherError, LauncherResult};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Deserialize)]
pub struct HeartbeatPayload {
    pub activity_state: Option<String>,
    pub current_instance: Option<String>,
    pub current_channel: Option<String>,
    pub presence_mode: Option<String>,
    pub custom_status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FriendActionPayload {
    pub action: String,
    pub target_id: Option<u64>,
    pub username: Option<String>,
    pub site_host: Option<String>,
    pub friendship_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PartyActionPayload {
    pub action: String,
    pub party_id: Option<u64>,
    pub target_id: Option<u64>,
    pub code: Option<String>,
    pub name: Option<String>,
    pub instance_slug: Option<String>,
    pub channel: Option<String>,
    pub max_members: Option<u8>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessagesQueryPayload {
    pub channel: String,
    pub party_id: Option<u64>,
    pub peer_id: Option<u64>,
    pub after_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendMessagePayload {
    pub channel: String,
    pub party_id: Option<u64>,
    pub peer_id: Option<u64>,
    pub body: String,
}

pub struct SocialClient<'a> {
    panel: &'a PanelClient,
    site_url: &'a str,
    access_token: &'a str,
}

impl<'a> SocialClient<'a> {
    pub fn new(panel: &'a PanelClient, site_url: &'a str, access_token: &'a str) -> Self {
        Self {
            panel,
            site_url,
            access_token,
        }
    }

    fn validate_path(path: &str) -> LauncherResult<&str> {
        let p = path.trim_start_matches('/');
        if !p.starts_with("utils/social/")
            || p.contains("..")
            || p.contains('?')
            || p.contains('#')
            || p.chars().any(char::is_whitespace)
        {
            return Err(LauncherError::InvalidUrl(format!(
                "Route sociale non autorisée : {path}"
            )));
        }
        Ok(p)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> LauncherResult<Value> {
        let clean = Self::validate_path(path)?;
        let mut url = self
            .panel
            .base_url()
            .join(clean)
            .map_err(|e| LauncherError::InvalidUrl(e.to_string()))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }

        let mut req = self
            .panel
            .http_client()
            .request(method, url.clone())
            .bearer_auth(self.access_token)
            .header("Accept", "application/json")
            .header("X-Social-Site", self.site_url);

        if let Some(payload) = body {
            req = req.json(&payload);
        }

        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                LauncherError::Timeout(url.to_string())
            } else {
                LauncherError::Network {
                    url: url.to_string(),
                    message: e.to_string(),
                }
            }
        })?;

        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let parsed = serde_json::from_str::<Value>(&text).ok();

        if (200..300).contains(&status) {
            return Ok(parsed.unwrap_or_else(|| json!({ "ok": true })));
        }

        if let Some(ref val) = parsed {
            // Service coupé depuis le panel : la page l'explique, ce n'est pas une panne.
            if status == 503 && val.get("disabled").and_then(Value::as_bool) == Some(true) {
                return Ok(json!({ "unsupported": true, "disabled": true }));
            }
            // Pseudo porté par plusieurs joueurs : la liste part à l'interface, qui laisse choisir.
            if status == 409 && val.get("choices").is_some_and(Value::is_array) {
                return Ok(val.clone());
            }
            if let Some(err_msg) = val.get("error").and_then(Value::as_str) {
                return Err(LauncherError::Internal(err_msg.to_string()));
            }
            if status == 422 {
                if let Some(msg) = val.get("message").and_then(Value::as_str) {
                    return Err(LauncherError::Internal(msg.to_string()));
                }
            }
        }

        // Un panel qui n'a pas encore les routes sociales renvoie 404/405/501 sans clé "error".
        if matches!(status, 404 | 405 | 501) {
            return Ok(json!({ "unsupported": true, "status": status }));
        }

        Err(LauncherError::HttpStatus {
            status,
            url: url.to_string(),
        })
    }

    pub async fn heartbeat(&self, p: HeartbeatPayload) -> LauncherResult<Value> {
        let mut body = serde_json::Map::new();
        if let Some(v) = p.activity_state {
            body.insert("activity_state".into(), Value::String(v));
        }
        if let Some(v) = p.current_instance {
            body.insert("current_instance".into(), Value::String(v));
        }
        if let Some(v) = p.current_channel {
            body.insert("current_channel".into(), Value::String(v));
        }
        if let Some(v) = p.presence_mode {
            body.insert("presence_mode".into(), Value::String(v));
        }
        if let Some(v) = p.custom_status {
            body.insert("custom_status".into(), Value::String(v));
        }
        self.request(Method::POST, "utils/social/heartbeat", &[], Some(Value::Object(body)))
            .await
    }

    pub async fn search(&self, query: &str) -> LauncherResult<Value> {
        let q = query.trim();
        if q.chars().count() < 2 {
            return Ok(json!({ "results": [] }));
        }
        self.request(Method::GET, "utils/social/search", &[("q", q.to_string())], None)
            .await
    }

    pub async fn friend_action(&self, p: FriendActionPayload) -> LauncherResult<Value> {
        match p.action.as_str() {
            "request" => {
                let mut body = serde_json::Map::new();
                if let Some(id) = p.target_id {
                    body.insert("target_id".into(), json!(id));
                }
                if let Some(u) = p.username {
                    body.insert("username".into(), json!(u));
                }
                if let Some(s) = p.site_host {
                    body.insert("site_host".into(), json!(s));
                }
                self.request(
                    Method::POST,
                    "utils/social/friends/request",
                    &[],
                    Some(Value::Object(body)),
                )
                .await
            }
            "accept" => {
                let id = p.friendship_id.ok_or_else(|| {
                    LauncherError::InvalidLaunchConfig("Identifiant de demande manquant.".into())
                })?;
                self.request(
                    Method::POST,
                    &format!("utils/social/friends/{id}/accept"),
                    &[],
                    Some(json!({})),
                )
                .await
            }
            "decline" => {
                let id = p.friendship_id.ok_or_else(|| {
                    LauncherError::InvalidLaunchConfig("Identifiant de demande manquant.".into())
                })?;
                self.request(
                    Method::POST,
                    &format!("utils/social/friends/{id}/decline"),
                    &[],
                    Some(json!({})),
                )
                .await
            }
            "remove" => {
                let id = p.target_id.ok_or_else(|| {
                    LauncherError::InvalidLaunchConfig("Identifiant du joueur manquant.".into())
                })?;
                self.request(Method::DELETE, &format!("utils/social/friends/{id}"), &[], None)
                    .await
            }
            "block" => {
                let id = p.target_id.ok_or_else(|| {
                    LauncherError::InvalidLaunchConfig("Identifiant du joueur manquant.".into())
                })?;
                self.request(
                    Method::POST,
                    "utils/social/friends/block",
                    &[],
                    Some(json!({ "target_id": id })),
                )
                .await
            }
            "unblock" => {
                let id = p.target_id.ok_or_else(|| {
                    LauncherError::InvalidLaunchConfig("Identifiant du joueur manquant.".into())
                })?;
                self.request(
                    Method::DELETE,
                    &format!("utils/social/friends/block/{id}"),
                    &[],
                    None,
                )
                .await
            }
            other => Err(LauncherError::InvalidLaunchConfig(format!(
                "Action amis inconnue : {other}"
            ))),
        }
    }

    pub async fn party_action(&self, p: PartyActionPayload) -> LauncherResult<Value> {
        let need_party = || {
            p.party_id.ok_or_else(|| {
                LauncherError::InvalidLaunchConfig("Identifiant de groupe manquant.".into())
            })
        };
        let need_target = || {
            p.target_id.ok_or_else(|| {
                LauncherError::InvalidLaunchConfig("Identifiant du joueur manquant.".into())
            })
        };

        match p.action.as_str() {
            "create" => {
                let mut body = serde_json::Map::new();
                if let Some(n) = p.name {
                    body.insert("name".into(), json!(n));
                }
                if let Some(i) = p.instance_slug {
                    body.insert("instance_slug".into(), json!(i));
                }
                if let Some(c) = p.channel {
                    body.insert("channel".into(), json!(c));
                }
                if let Some(m) = p.max_members {
                    body.insert("max_members".into(), json!(m));
                }
                self.request(Method::POST, "utils/social/parties", &[], Some(Value::Object(body)))
                    .await
            }
            "join_code" => {
                let code = p.code.unwrap_or_default();
                self.request(
                    Method::POST,
                    "utils/social/parties/join-code",
                    &[],
                    Some(json!({ "code": code })),
                )
                .await
            }
            "invite" => {
                let id = need_party()?;
                let target_id = need_target()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/invite"),
                    &[],
                    Some(json!({ "target_id": target_id })),
                )
                .await
            }
            "accept" => {
                let id = need_party()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/accept"),
                    &[],
                    Some(json!({})),
                )
                .await
            }
            "decline" => {
                let id = need_party()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/decline"),
                    &[],
                    Some(json!({})),
                )
                .await
            }
            "leave" => {
                let id = need_party()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/leave"),
                    &[],
                    Some(json!({})),
                )
                .await
            }
            "kick" => {
                let id = need_party()?;
                let target_id = need_target()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/kick"),
                    &[],
                    Some(json!({ "target_id": target_id })),
                )
                .await
            }
            "transfer" => {
                let id = need_party()?;
                let target_id = need_target()?;
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/transfer"),
                    &[],
                    Some(json!({ "target_id": target_id })),
                )
                .await
            }
            "update_instance" => {
                let id = need_party()?;
                let mut body = serde_json::Map::new();
                if let Some(i) = p.instance_slug {
                    body.insert("instance_slug".into(), json!(i));
                }
                if let Some(c) = p.channel {
                    body.insert("channel".into(), json!(c));
                }
                if let Some(n) = p.name {
                    body.insert("name".into(), json!(n));
                }
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/instance"),
                    &[],
                    Some(Value::Object(body)),
                )
                .await
            }
            "launch" => {
                let id = need_party()?;
                let mut body = serde_json::Map::new();
                if let Some(i) = p.instance_slug {
                    body.insert("instance_slug".into(), json!(i));
                }
                if let Some(c) = p.channel {
                    body.insert("channel".into(), json!(c));
                }
                self.request(
                    Method::POST,
                    &format!("utils/social/parties/{id}/launch"),
                    &[],
                    Some(Value::Object(body)),
                )
                .await
            }
            other => Err(LauncherError::InvalidLaunchConfig(format!(
                "Action de groupe inconnue : {other}"
            ))),
        }
    }

    pub async fn get_messages(&self, p: MessagesQueryPayload) -> LauncherResult<Value> {
        let mut q = vec![("channel", p.channel)];
        if let Some(id) = p.party_id {
            q.push(("party_id", id.to_string()));
        }
        if let Some(id) = p.peer_id {
            q.push(("peer_id", id.to_string()));
        }
        if let Some(id) = p.after_id {
            q.push(("after_id", id.to_string()));
        }
        self.request(Method::GET, "utils/social/messages", &q, None)
            .await
    }

    pub async fn report_message(&self, message_id: u64) -> LauncherResult<Value> {
        self.request(
            Method::POST,
            &format!("utils/social/messages/{message_id}/report"),
            &[],
            Some(json!({})),
        )
        .await
    }

    pub async fn send_message(&self, p: SendMessagePayload) -> LauncherResult<Value> {
        let mut body = serde_json::Map::new();
        body.insert("channel".into(), json!(p.channel));
        body.insert("body".into(), json!(p.body));
        if let Some(id) = p.party_id {
            body.insert("party_id".into(), json!(id));
        }
        if let Some(id) = p.peer_id {
            body.insert("peer_id".into(), json!(id));
        }
        self.request(
            Method::POST,
            "utils/social/messages",
            &[],
            Some(Value::Object(body)),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HttpTimeouts;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_once(response: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            sock.write_all(response.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
            raw
        });
        (format!("http://{addr}/"), handle)
    }

    #[test]
    fn path_validation_rejects_escape() {
        assert!(SocialClient::validate_path("utils/social/heartbeat").is_ok());
        assert!(SocialClient::validate_path("utils/social/../api").is_err());
        assert!(SocialClient::validate_path("admin/users").is_err());
        assert!(SocialClient::validate_path("utils/social/search?x=1").is_err());
    }

    #[tokio::test]
    async fn heartbeat_sends_bearer_and_site_headers() {
        let body = r#"{"me":{"id":7},"friends":[]}"#;
        let resp = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .into_boxed_str(),
        );
        let (base, srv) = spawn_mock_once(resp).await;
        let panel = PanelClient::new(&base, HttpTimeouts::default()).unwrap();
        let client = SocialClient::new(&panel, "https://pokeland.fr/", "secret-token-42");

        let out = client
            .heartbeat(HeartbeatPayload {
                activity_state: Some("in_game".into()),
                current_instance: Some("pokeland".into()),
                current_channel: Some("stable".into()),
                presence_mode: Some("online".into()),
                custom_status: None,
            })
            .await
            .unwrap();

        assert_eq!(out["me"]["id"], 7);
        let raw_req = srv.await.unwrap();
        assert!(raw_req.starts_with("POST /utils/social/heartbeat HTTP/1.1"));
        assert!(raw_req.to_lowercase().contains("authorization: bearer secret-token-42"));
        assert!(raw_req.to_lowercase().contains("x-social-site: https://pokeland.fr/"));
    }

    #[tokio::test]
    async fn api_error_message_is_surfaced_and_missing_route_is_unsupported() {
        let err_body = r#"{"error":"Joueur introuvable."}"#;
        let err_resp = Box::leak(
            format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                err_body.len(),
                err_body
            )
            .into_boxed_str(),
        );
        let (base1, _s1) = spawn_mock_once(err_resp).await;
        let panel1 = PanelClient::new(&base1, HttpTimeouts::default()).unwrap();
        let client1 = SocialClient::new(&panel1, "https://geoventure.fr/", "tok");
        let err = client1
            .friend_action(FriendActionPayload {
                action: "request".into(),
                target_id: None,
                username: Some("Inconnu".into()),
                site_host: None,
                friendship_id: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Joueur introuvable"));

        let missing_resp = "HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\nContent-Length: 9\r\n\r\nNot Found";
        let (base2, _s2) = spawn_mock_once(missing_resp).await;
        let panel2 = PanelClient::new(&base2, HttpTimeouts::default()).unwrap();
        let client2 = SocialClient::new(&panel2, "https://geoventure.fr/", "tok");
        let val = client2
            .heartbeat(HeartbeatPayload {
                activity_state: None,
                current_instance: None,
                current_channel: None,
                presence_mode: None,
                custom_status: None,
            })
            .await
            .unwrap();
        assert_eq!(val["unsupported"], true);
    }

    #[tokio::test]
    async fn disabled_service_and_homonyms_are_not_errors() {
        for (status, body, field) in [
            ("503 Service Unavailable", r#"{"error":"Coupe.","disabled":true}"#, "disabled"),
            ("409 Conflict", r#"{"error":"Plusieurs joueurs.","choices":[{"id":4}]}"#, "choices"),
        ] {
            let resp = Box::leak(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .into_boxed_str(),
            );
            let (base, _srv) = spawn_mock_once(resp).await;
            let panel = PanelClient::new(&base, HttpTimeouts::default()).unwrap();
            let val = SocialClient::new(&panel, "https://geoventure.fr/", "tok")
                .report_message(12)
                .await
                .unwrap();
            assert!(!val[field].is_null(), "{field}");
        }
    }
}
