use crate::{
    ApiError, App, lan,
    stream::{Input, Session},
};
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

mod input;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
enum Action {
    Request,
    Poll,
    Input { events: Vec<input::Event> },
    Release,
}

#[derive(Deserialize)]
pub struct Message {
    session: u64,
    token: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Active,
    Ended,
    Busy,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Viewer {
    pub ip: IpAddr,
    pub code: String,
    pub active: bool,
    id: u64,
}

struct Lease {
    viewer: Viewer,
    token: String,
    expires: Instant,
    held: input::Held,
}

#[derive(Default)]
pub struct Control {
    source: Option<Input>,
    lease: Option<Lease>,
    next_id: u64,
}

impl Control {
    pub fn set_source(&mut self, source: Input) {
        if let Some(lease) = &mut self.lease {
            lease.held = input::Held::default();
        }
        self.source = Some(source);
    }

    fn expire(&mut self) {
        if self
            .lease
            .as_ref()
            .is_some_and(|lease| lease.expires <= Instant::now())
        {
            self.lease = None;
        }
    }

    pub fn viewer(&mut self) -> Option<Viewer> {
        self.expire();
        self.lease.as_ref().map(|lease| lease.viewer.clone())
    }

    pub fn decide(&mut self, viewer: &Viewer, allow: bool) {
        self.expire();
        if let Some(lease) = &mut self.lease
            && lease.viewer == *viewer
        {
            if allow {
                lease.viewer.active = true;
                lease.expires = Instant::now() + Duration::from_secs(5);
            } else {
                self.lease = None;
            }
        }
    }

    fn receive(&mut self, peer: IpAddr, message: Message, height: u32) -> Result<Status, ApiError> {
        self.expire();
        if message.token.len() != 32 || !message.token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::bad("Некорректный идентификатор зрителя."));
        }
        if matches!(message.action, Action::Request) && self.lease.is_none() {
            self.next_id += 1;
            self.lease = Some(Lease {
                viewer: Viewer {
                    ip: peer,
                    code: message.token[..4].to_uppercase(),
                    active: false,
                    id: self.next_id,
                },
                token: message.token,
                expires: Instant::now() + Duration::from_secs(30),
                held: input::Held::default(),
            });
            return Ok(Status::Pending);
        }
        let Some(lease) = &mut self.lease else {
            return Ok(Status::Ended);
        };
        if lease.viewer.ip != peer || lease.token != message.token {
            return Ok(if matches!(message.action, Action::Request) {
                Status::Busy
            } else {
                Status::Ended
            });
        }
        if matches!(message.action, Action::Release) {
            self.lease = None;
            return Ok(Status::Ended);
        }
        if !lease.viewer.active {
            return Ok(Status::Pending);
        }
        if let Action::Input { events } = message.action {
            if events.len() > 64 {
                return Err(ApiError::bad("Слишком много событий ввода."));
            }
            if let Some(source) = &self.source {
                for event in events {
                    lease.held.apply(source, height, event);
                }
            }
        }
        lease.expires = Instant::now() + Duration::from_secs(5);
        Ok(Status::Active)
    }
}

pub async fn watch(session: Arc<Session>) {
    let mut timer = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = session.stop.cancelled() => {
                session.control.lock().unwrap().lease = None;
                return;
            }
            _ = timer.tick() => session.control.lock().unwrap().expire(),
        }
    }
}

pub async fn handle(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(message): Json<Message>,
) -> Result<Json<Status>, ApiError> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if peer.ip().is_loopback()
        || origin.is_some_and(|origin| !app.addresses.iter().any(|a| a == origin))
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Управление доступно из локальной сети.".into(),
        ));
    }
    let Some(session) = app.current() else {
        return Ok(Json(Status::Ended));
    };
    let mut control = session.control.lock().unwrap();
    if !session.is_live()
        || session.id != message.session
        || matches!(session.settings.source, crate::stream::Source::Test)
    {
        return Ok(Json(Status::Ended));
    }
    control
        .receive(peer.ip(), message, session.settings.height)
        .map(Json)
}

pub async fn proxy(
    State(app): State<App>,
    Query(target): Query<lan::Target>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|v| v != "application/json")
    {
        return Err(ApiError::bad("Ожидается JSON."));
    }
    let url = app.lan.target(&target.url)?;
    if app.addresses.contains(&url) {
        return Err(ApiError::bad(
            "Локальный предпросмотр работает без управления.",
        ));
    }
    let response = app
        .http
        .post(format!("{url}/api/control"))
        .header(header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(2))
        .body(body)
        .send()
        .await
        .map_err(ApiError::network)?;
    let status = response.status();
    let reply: Status = response.json().await.map_err(ApiError::network)?;
    Ok((status, Json(reply)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(op: &str, token: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "session": 1, "token": token.repeat(32), "op": op,
            "events": [{"type":"move","x":0.5,"y":0.5}]
        }))
        .unwrap()
    }

    #[test]
    fn only_approved_viewer_can_control_until_revoked() {
        let mut control = Control::default();
        let peer = "192.168.1.55".parse().unwrap();
        let other = "192.168.1.56".parse().unwrap();
        let mut receive = |op, key| control.receive(peer, message(op, key), 1080).unwrap();
        assert!(receive("input", "a") == Status::Ended);
        assert!(receive("request", "a") == Status::Pending);
        assert!(receive("input", "a") == Status::Pending);
        assert!(receive("request", "b") == Status::Busy);
        let request = control.viewer().unwrap();
        control.decide(&request, true);
        assert!(control.receive(other, message("input", "a"), 1080).unwrap() == Status::Ended);
        assert!(control.receive(peer, message("input", "a"), 1080).unwrap() == Status::Active);
        let approved = control.viewer().unwrap();
        control.decide(&approved, false);
        assert!(control.receive(peer, message("input", "a"), 1080).unwrap() == Status::Ended);
        control
            .receive(peer, message("request", "b"), 1080)
            .unwrap();
        control.decide(&request, true);
        assert!(!control.viewer().unwrap().active);
        control.lease.as_mut().unwrap().expires = Instant::now();
        assert!(control.viewer().is_none());
    }
}
