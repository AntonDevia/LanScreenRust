use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{ConnectInfo, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

use crate::{ApiError, App};

const DISCOVERY_PORT: u16 = 42039;
const DISCOVER: &[u8] = b"LANPLAY-1 WHO";
const TEST_BYTES: usize = 16 * 1024 * 1024;
const SAMPLE_BYTES: usize = 128 * 1024;
static BLOCK: [u8; 65536] = [0x6a; 65536];

#[derive(Clone, Copy)]
pub struct Subnet {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
}

impl Subnet {
    pub fn contains(self, ip: Ipv4Addr) -> bool {
        let mask = u32::from(self.mask);
        let address = u32::from(ip);
        ip.is_private()
            && mask != 0
            && address != u32::from(self.broadcast())
            && address & !mask != 0
            && address & mask == u32::from(self.ip) & mask
    }

    fn broadcast(self) -> Ipv4Addr {
        (u32::from(self.ip) | !u32::from(self.mask)).into()
    }
}

pub fn interfaces() -> Vec<Subnet> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(addr) if addr.ip.is_private() => Some(Subnet {
                ip: addr.ip,
                mask: addr.netmask,
            }),
            _ => None,
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    pub url: String,
    pub name: String,
    pub live: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Measurement {
    pub upload_mbps: f64,
    pub download_mbps: f64,
    pub rtt_ms: f64,
    pub override_mbps: Option<f64>,
}

impl Measurement {
    pub fn budget(&self) -> f64 {
        self.override_mbps.unwrap_or(self.upload_mbps)
    }
}

pub struct Lan {
    pub subnets: Vec<Subnet>,
    pub peers: Mutex<BTreeMap<String, Measurement>>,
    pub test: Arc<tokio::sync::Semaphore>,
}

impl Lan {
    pub fn new(subnets: Vec<Subnet>) -> Self {
        Self {
            subnets,
            peers: Mutex::default(),
            test: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        self.subnets.iter().any(|net| net.contains(ip))
    }

    pub fn target(&self, input: &str) -> Result<String, ApiError> {
        let address = input.trim().strip_prefix("http://").unwrap_or(input.trim());
        let address = address.trim_end_matches('/');
        let addr: SocketAddrV4 = address.parse().map_err(|_| {
            ApiError::bad("Введите локальный IPv4 и порт, например 192.168.1.15:42040.")
        })?;
        if addr.port() == 0 || !self.allows(*addr.ip()) {
            return Err(ApiError::bad(
                "Устройство должно находиться в вашей локальной IPv4-подсети.",
            ));
        }
        Ok(format!("http://{addr}"))
    }
}

#[derive(Serialize, Deserialize)]
struct Announcement {
    name: String,
    port: u16,
    live: bool,
}

pub async fn announce(app: App) -> std::io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await?;
    let mut buffer = [0u8; 1024];
    loop {
        let (size, origin) = socket.recv_from(&mut buffer).await?;
        let SocketAddr::V4(origin) = origin else {
            continue;
        };
        if &buffer[..size] != DISCOVER || !app.lan.allows(*origin.ip()) {
            continue;
        }
        let reply = Announcement {
            name: app.name.clone(),
            port: app.port,
            live: app.current().is_some_and(|session| session.is_live()),
        };
        if let Ok(bytes) = serde_json::to_vec(&reply) {
            let _ = socket.send_to(&bytes, origin).await;
        }
    }
}

pub async fn discover(State(app): State<App>) -> Result<Json<Vec<Peer>>, ApiError> {
    let mut tasks = tokio::task::JoinSet::new();
    for subnet in app.lan.subnets.iter().copied() {
        tasks.spawn(scan_interface(subnet));
    }
    let mut peers = BTreeMap::new();
    while let Some(Ok(found)) = tasks.join_next().await {
        for peer in found {
            peers.insert(peer.url.clone(), peer);
        }
    }
    Ok(Json(peers.into_values().collect()))
}

async fn scan_interface(subnet: Subnet) -> Vec<Peer> {
    let mut peers = BTreeMap::new();
    let Ok(socket) = UdpSocket::bind((subnet.ip, 0)).await else {
        return Vec::new();
    };
    if socket.set_broadcast(true).is_err() {
        return Vec::new();
    }
    let to = (subnet.broadcast(), DISCOVERY_PORT);
    if socket.send_to(DISCOVER, to).await.is_err() {
        return Vec::new();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(850);
    let mut buffer = [0u8; 1024];
    while let Ok(Ok((size, from))) =
        tokio::time::timeout_at(deadline, socket.recv_from(&mut buffer)).await
    {
        let SocketAddr::V4(from) = from else { continue };
        if !subnet.contains(*from.ip()) || *from.ip() == subnet.ip {
            continue;
        }
        let Ok(peer) = serde_json::from_slice::<Announcement>(&buffer[..size]) else {
            continue;
        };
        let url = format!("http://{}:{}", from.ip(), peer.port);
        if peer.port != 0 && peer.name.chars().count() <= 100 && peers.len() < 128 {
            peers.insert(
                url.clone(),
                Peer {
                    url,
                    name: peer.name,
                    live: peer.live,
                },
            );
        }
    }
    peers.into_values().collect()
}

pub async fn ping() -> &'static str {
    "LANPLAY-1"
}

#[derive(Deserialize)]
pub struct TestSize {
    bytes: Option<usize>,
}

impl TestSize {
    fn bytes(self) -> Result<usize, StatusCode> {
        let bytes = self.bytes.unwrap_or(TEST_BYTES);
        if !(SAMPLE_BYTES..=TEST_BYTES).contains(&bytes) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(bytes)
    }
}

pub async fn download(
    State(app): State<App>,
    axum::extract::Query(size): axum::extract::Query<TestSize>,
) -> Response {
    let bytes = match size.bytes() {
        Ok(bytes) => bytes,
        Err(status) => return status.into_response(),
    };
    let Ok(permit) = app.lan.test.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut left = bytes;
        while left > 0 {
            let size = left.min(BLOCK.len());
            yield Ok::<_, std::io::Error>(Bytes::from_static(&BLOCK[..size]));
            left -= size;
        }
    };
    (
        [(header::CONTENT_LENGTH, bytes.to_string())],
        Body::from_stream(stream),
    )
        .into_response()
}

pub async fn upload(
    State(app): State<App>,
    axum::extract::Query(size): axum::extract::Query<TestSize>,
    body: axum::extract::Request,
) -> Response {
    let bytes = match size.bytes() {
        Ok(bytes) => bytes,
        Err(status) => return status.into_response(),
    };
    let Ok(_permit) = app.lan.test.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    match tokio::time::timeout(
        Duration::from_secs(8),
        axum::body::to_bytes(body.into_body(), bytes),
    )
    .await
    {
        Ok(Ok(data)) if data.len() == bytes => StatusCode::NO_CONTENT,
        Ok(_) => StatusCode::BAD_REQUEST,
        Err(_) => StatusCode::REQUEST_TIMEOUT,
    }
    .into_response()
}

#[derive(Deserialize)]
pub struct Target {
    pub url: String,
}

pub async fn measure(
    State(app): State<App>,
    Json(input): Json<Target>,
) -> Result<Json<Measurement>, ApiError> {
    let url = app.lan.target(&input.url)?;
    let _job = app
        .measure_job
        .try_acquire()
        .map_err(|_| ApiError::bad("Замер уже идёт."))?;
    let probe = app.http.get(format!("{url}/test/ping"));
    let start = Instant::now();
    if probe
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(ApiError::network)?
        .text()
        .await
        .map_err(ApiError::network)?
        != "LANPLAY-1"
    {
        return Err(ApiError::bad("На этом адресе не запущен LanScreenRust."));
    }
    let rtt_ms = start.elapsed().as_secs_f64() * 1000.0;
    let download_sample = fetch_sample(&app, &url, SAMPLE_BYTES).await?;
    let download_size = sample_size(download_sample);
    let download_mbps = if download_size == SAMPLE_BYTES {
        download_sample
    } else {
        fetch_sample(&app, &url, download_size).await?
    };
    let upload_sample = send_sample(&app, &url, SAMPLE_BYTES).await?;
    let upload_size = sample_size(upload_sample);
    let upload_mbps = if upload_size == SAMPLE_BYTES {
        upload_sample
    } else {
        send_sample(&app, &url, upload_size).await?
    };
    let mut stored = app.lan.peers.lock().unwrap();
    let measurement = Measurement {
        upload_mbps,
        download_mbps,
        rtt_ms,
        override_mbps: stored.get(&url).and_then(|current| current.override_mbps),
    };
    stored.insert(url, measurement.clone());
    Ok(Json(measurement))
}

fn sample_size(speed: f64) -> usize {
    // Aim for roughly a quarter second of data and cap fast links at 16 MiB.
    ((speed * 1e6 / 32.0) as usize).clamp(SAMPLE_BYTES, TEST_BYTES)
}

async fn fetch_sample(app: &App, url: &str, size: usize) -> Result<f64, ApiError> {
    let start = Instant::now();
    let mut download = app
        .http
        .get(format!("{url}/test/download?bytes={size}"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(ApiError::network)?;
    let mut bytes = 0;
    while let Some(chunk) = download.chunk().await.map_err(ApiError::network)? {
        bytes += chunk.len();
        if bytes > size {
            break;
        }
    }
    if bytes != size {
        return Err(ApiError::bad("Устройство вернуло неполный тестовый поток."));
    }
    Ok(megabits(bytes, start))
}

async fn send_sample(app: &App, url: &str, size: usize) -> Result<f64, ApiError> {
    let payload = vec![0x6a; size];
    let start = Instant::now();
    app.http
        .post(format!("{url}/test/upload?bytes={size}"))
        .timeout(Duration::from_secs(5))
        .body(payload)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(ApiError::network)?;
    Ok(megabits(size, start))
}

fn megabits(bytes: usize, start: Instant) -> f64 {
    (bytes as f64 * 8.0 / 1e6 / start.elapsed().as_secs_f64().max(0.0001)).min(100_000.0)
}

#[derive(Deserialize)]
pub struct Override {
    pub url: String,
    pub mbps: Option<f64>,
}

pub async fn edit(
    State(app): State<App>,
    Json(input): Json<Override>,
) -> Result<Json<Measurement>, ApiError> {
    if input
        .mbps
        .is_some_and(|mbps| !mbps.is_finite() || !(1.0..=100_000.0).contains(&mbps))
    {
        return Err(ApiError::bad("Введите скорость от 1 до 100 000 Мбит/с."));
    }
    let mut stored = app.lan.peers.lock().unwrap();
    let measurement = stored
        .get_mut(&input.url)
        .ok_or_else(|| ApiError::bad("Сначала запустите замер."))?;
    measurement.override_mbps = input.mbps;
    Ok(Json(measurement.clone()))
}

pub async fn report(
    State(app): State<App>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    Json(input): Json<Measurement>,
) -> Result<StatusCode, ApiError> {
    if [input.upload_mbps, input.download_mbps, input.rtt_ms]
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=100_000.0).contains(value))
    {
        return Err(ApiError::bad("Проверьте результаты замера."));
    }
    let label = format!("Браузер · {}", from.ip());
    let mut stored = app.lan.peers.lock().unwrap();
    let override_mbps = stored.get(&label).and_then(|value| value.override_mbps);
    stored.insert(
        label,
        Measurement {
            upload_mbps: input.download_mbps,
            download_mbps: input.upload_mbps,
            rtt_ms: input.rtt_ms,
            override_mbps,
        },
    );
    Ok(StatusCode::NO_CONTENT)
}
