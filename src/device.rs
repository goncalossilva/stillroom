//! Direct local control of awake BLOOMIN8 frames; no Home Assistant or BLE.
//!
//! Wire formats: [BLOOMIN8 Schedule Pull API][pull]. Device verification follows
//! the vendor's `_http._tcp.local.` discovery flow.
//!
//! [pull]: https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md

mod rendition;
mod smart_enhance;
#[cfg(test)]
mod tests;

pub(crate) use rendition::{
    CropRect, CropSubject, cover_crop, enhanced_thumbnail, render, render_portrait,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, ImageReader, Limits};
use jiff::Timestamp;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::{Response, StatusCode};
use ureq::{Agent, SendBody};
use url::Url;
use uuid::Uuid;

const DEVICE_INFO: &str = "/deviceInfo";
const PULL_SETTINGS: &str = "/upstream/pull_settings";
const HTTP_SERVICE: &str = "_http._tcp.local.";
const HTTP_PORT: u16 = 80;
const BROWSE_TIME: Duration = Duration::from_secs(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CANDIDATES: usize = 25;
const MAX_DEVICE_JSON: u64 = 32 * 1024;
const MAX_JPEG: u64 = 16 * 1024 * 1024;
const DEFAULT_PANEL_SIZE: (u32, u32) = (1200, 1600);
const MAX_PANEL_DIMENSION: u32 = 4096;
const PREVIEW_SIZE: u32 = 512;

#[derive(Debug)]
pub struct Panel {
    /// Device serial, never its current DHCP address or its pull `device_id`.
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub host: String,
    pub battery: Option<u8>,
    pub version: Option<String>,
    /// A device-local JPEG path, never an upstream URL.
    pub image: Option<String>,
}

/// Browse DNS-SD, then return only candidates verified by their local API.
pub fn discover() -> Result<Value, String> {
    let daemon = ServiceDaemon::new().map_err(|err| format!("mDNS unavailable: {err}"))?;
    let addresses = browse_addresses(&daemon);
    let _ = daemon.shutdown();
    let addresses = addresses?;
    let agent = device_agent();

    // _http._tcp is not specific to canvases. Bound HTTP fanout and wait time.
    let candidates = thread::scope(|scope| {
        let probes: Vec<_> = addresses
            .into_iter()
            .filter_map(|ip| {
                let agent = &agent;
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        verify_at(agent, SocketAddrV4::new(ip, HTTP_PORT))
                    })
                    .ok()
            })
            .collect();
        let mut by_serial = BTreeMap::new();
        for (panel, name) in probes
            .into_iter()
            .filter_map(|probe| probe.join().ok()?.ok())
        {
            by_serial.entry(panel.id).or_insert((panel.host, name));
        }
        by_serial
            .into_values()
            .map(|(host, name)| json!({"host": host, "name": name}))
            .collect::<Vec<_>>()
    });
    Ok(json!({"candidates": candidates}))
}

/// Verify a manually entered frame address. Call from a blocking worker.
pub fn probe(host: &str) -> Result<Panel, String> {
    verify_at(&device_agent(), endpoint(host)?).map(|(panel, _)| panel)
}

/// A DHCP lease can change while a frame is asleep.
pub fn verified_panel(host: &str, expected_serial: &str) -> Result<Panel, String> {
    verify_serial(&device_agent(), endpoint(host)?, expected_serial)
}

/// Best-effort dashboard JPEG from the verified frame's local gallery. Call from a blocking worker.
pub fn current_image(panel: &Panel) -> Option<Vec<u8>> {
    let (gallery, name) = local_gallery_image(panel.image.as_deref()?)?;
    if matches!(name, "stillroom_P.jpg" | "stillroom_L.jpg") {
        // Never import a second copy of a Show now upload, even after library deletion.
        return None;
    }
    let addr = endpoint(&panel.host).ok()?;
    let mut url = Url::parse(&format!("http://{addr}")).ok()?;
    url.path_segments_mut()
        .ok()?
        .extend(["gallerys", gallery, name]);
    let mut response = device_agent()
        .get(url.as_str())
        .config()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .ok()?;
    if response.status() != StatusCode::OK {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_JPEG)
        .read_to_vec()
        .ok()?;
    preview_jpeg(bytes, name.ends_with("_L.jpg"))
}

/// Upload acceptance from a freshly verified panel is not confirmation of display.
pub fn show_now(panel: &Panel, photo: &Path) -> Result<(), String> {
    let addr = endpoint(&panel.host)?;
    let name = upload_name(photo).ok_or("The rendition filename must end with _P.jpg or _L.jpg")?;
    let file = File::open(photo).map_err(|_| "Could not open the frame rendition")?;
    let size = file
        .metadata()
        .ok()
        .filter(|metadata| metadata.is_file() && (1..=MAX_JPEG).contains(&metadata.len()))
        .map(|metadata| metadata.len())
        .ok_or("Invalid frame rendition size")?;

    upload_at(&device_agent(), addr, name, file.take(size), size)
}

/// Configure an awake frame after confirming that its serial matches the approved device.
/// The caller must supply the validated, canonical `APP_URL` origin and persist the token first.
pub(crate) fn provision_verified(
    host: &str,
    expected_serial: &str,
    origin: &str,
    token: &str,
    first_wake: &str,
) -> Result<(), String> {
    provision_at(endpoint(host)?, expected_serial, origin, token, first_wake)
}

fn browse_addresses(daemon: &ServiceDaemon) -> Result<BTreeSet<Ipv4Addr>, String> {
    let events = daemon
        .browse(HTTP_SERVICE)
        .map_err(|err| format!("Could not browse for awake frames: {err}"))?;
    let deadline = Instant::now() + BROWSE_TIME;
    let mut addresses = BTreeSet::new();
    while addresses.len() < MAX_CANDIDATES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match events.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(service)) if service.get_port() == HTTP_PORT => {
                for address in service.get_addresses() {
                    if let IpAddr::V4(ip) = address.to_ip_addr()
                        && trusted_ip(ip)
                    {
                        addresses.insert(ip);
                        if addresses.len() == MAX_CANDIDATES {
                            break;
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(addresses)
}

fn device_agent() -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_response_header_size(16 * 1024)
        .build()
        .into()
}

pub(crate) fn endpoint(host: &str) -> Result<SocketAddrV4, String> {
    let ip = host
        .trim()
        .parse::<Ipv4Addr>()
        .ok()
        .filter(|&ip| trusted_ip(ip))
        .ok_or("Enter the frame's private IPv4 address without a port, path, or scheme")?;
    Ok(SocketAddrV4::new(ip, HTTP_PORT))
}

fn trusted_ip(ip: Ipv4Addr) -> bool {
    // RFC 1918 only: no DNS lookups, loopback, cloud link-local, or special-use ranges.
    ip.is_private()
}

fn verify_at(agent: &Agent, endpoint: SocketAddrV4) -> Result<(Panel, String), String> {
    let response = agent.get(format!("http://{endpoint}{DEVICE_INFO}")).call();
    let info: DeviceInfo = device_json(response, "verify the awake frame")?;
    info.verify(*endpoint.ip())
}

fn provision_at(
    endpoint: SocketAddrV4,
    expected_serial: &str,
    origin: &str,
    token: &str,
    first_wake: &str,
) -> Result<(), String> {
    let settings = PullSettings::new(origin, token, first_wake)?;
    let agent = device_agent();
    verify_serial(&agent, endpoint, expected_serial)?;
    let response = agent
        .put(format!("http://{endpoint}{PULL_SETTINGS}"))
        .send_json(&settings);
    let updated: PullSettingsResponse = device_json(response, "enable scheduled pulling")?;
    if !updated.upstream_on {
        return Err("The frame did not enable scheduled pulling".into());
    }
    Ok(())
}

fn verify_serial(
    agent: &Agent,
    addr: SocketAddrV4,
    expected_serial: &str,
) -> Result<Panel, String> {
    let (panel, _) = verify_at(agent, addr)?;
    if expected_serial != panel.id {
        return Err("The serial at this address changed; verify the frame again".into());
    }
    Ok(panel)
}

fn local_gallery_image(path: &str) -> Option<(&str, &str)> {
    let (gallery, file) = path.strip_prefix("/gallerys/")?.split_once('/')?;
    if path.len() > 1024
        || [gallery, file].into_iter().any(|segment| {
            segment.trim().is_empty()
                || matches!(segment, "." | "..")
                || segment
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '/' | '\\' | '%' | '?' | '#'))
        })
    {
        return None;
    }
    let (stem, ext) = file.rsplit_once('.')?;
    (!stem.is_empty() && (ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg")))
        .then_some((gallery, file))
}

fn preview_jpeg(bytes: Vec<u8>, landscape: bool) -> Option<Vec<u8>> {
    if !bytes.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PANEL_DIMENSION);
    limits.max_image_height = Some(MAX_PANEL_DIMENSION);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let thumbnail = reader.decode().ok()?.thumbnail(PREVIEW_SIZE, PREVIEW_SIZE);
    let thumbnail = if landscape {
        // The frame displays _L.jpg by rotating the clockwise-stored pixels back.
        thumbnail.rotate270()
    } else {
        thumbnail
    };
    let mut preview = Vec::new();
    JpegEncoder::new(&mut preview)
        .encode_image(&thumbnail.into_rgb8())
        .ok()?;
    Some(preview)
}

fn upload_name(photo: &Path) -> Option<&'static str> {
    // Do not share the local cache key or accumulate a new gallery item on every upload.
    let name = photo.file_name()?.to_str()?;
    if name.ends_with("_P.jpg") {
        Some("stillroom_P.jpg")
    } else if name.ends_with("_L.jpg") {
        Some("stillroom_L.jpg")
    } else {
        None
    }
}

fn upload_at(
    agent: &Agent,
    addr: SocketAddrV4,
    name: &str,
    jpeg: impl Read,
    size: u64,
) -> Result<(), String> {
    let boundary = format!("stillroom-{}", Uuid::new_v4().simple());
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{name}\"\r\nContent-Type: image/jpeg\r\n\r\n"
    );
    let tail = format!("\r\n--{boundary}--\r\n");
    let length = size + (head.len() + tail.len()) as u64;
    let mut multipart = head.as_bytes().chain(jpeg).chain(tail.as_bytes());
    let response = agent
        .post(format!(
            "http://{addr}/upload?show_now=1&gallery=default&filename={name}"
        ))
        .config()
        .timeout_global(Some(UPLOAD_TIMEOUT))
        .build()
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("Content-Length", length)
        .send(SendBody::from_reader(&mut multipart));
    if let Ok(response) = &response
        && response.status() != StatusCode::OK
    {
        return Err(format!(
            "Could not show the photo: HTTP {}",
            response.status()
        ));
    }
    // Firmware returns JSON as text/javascript. HTTP 200 alone isn't confirmation.
    let reply: UploadResponse = device_json(response, "show the photo")?;
    if reply.status != 100 {
        return Err("The frame did not accept the photo".into());
    }
    Ok(())
}

#[derive(Deserialize)]
struct UploadResponse {
    status: u32,
}

fn device_json<T: serde::de::DeserializeOwned>(
    response: Result<Response<ureq::Body>, ureq::Error>,
    action: &str,
) -> Result<T, String> {
    let mut response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            return Err(format!("Could not {action}: HTTP {}", response.status()));
        }
        Err(ureq::Error::StatusCode(code)) => {
            return Err(format!("Could not {action}: HTTP {code}"));
        }
        Err(_) => return Err(format!("Could not {action}: frame unreachable")),
    };
    response
        .body_mut()
        .with_config()
        .limit(MAX_DEVICE_JSON)
        .read_json()
        .map_err(|_| format!("Could not {action}: invalid response from the frame"))
}

#[derive(Deserialize)]
struct DeviceInfo {
    sn: Option<String>,
    bt_mac: Option<String>,
    ms_code: Option<String>,
    #[serde(rename = "type")]
    device_type: Option<String>,
    name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(default)]
    battery: Value,
    #[serde(default)]
    version: Value,
    #[serde(default)]
    image: Value,
}

impl DeviceInfo {
    fn verify(self, ip: Ipv4Addr) -> Result<(Panel, String), String> {
        // Match the official integration's discovery signature, not a mutable device name.
        let serial = self.sn.as_deref().map(str::trim).unwrap_or_default();
        let vendor_matches = self.ms_code.as_deref().map(str::trim) == Some("ARPO")
            || self.device_type.as_deref().map(str::trim) == Some("warptrek");
        if !vendor_matches
            || serial.is_empty()
            || serial.len() > 128
            || serial.chars().any(char::is_control)
            || !self.bt_mac.as_deref().is_some_and(valid_mac)
        {
            return Err("The local API did not identify a BLOOMIN8 Canvas".into());
        }
        let (width, height) = self.width.zip(self.height).unwrap_or(DEFAULT_PANEL_SIZE);
        let (width, height) = portrait_dimensions(width, height)?;
        let mut name = self.name.as_deref().unwrap_or_default().trim().to_owned();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            name = format!("BLOOMIN8 Canvas ({serial})");
        }
        let battery = self
            .battery
            .as_u64()
            .and_then(|pct| u8::try_from(pct).ok())
            .filter(|&pct| pct <= 100);
        let version = self
            .version
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            .map(str::to_owned);
        let image = self
            .image
            .as_str()
            .filter(|path| local_gallery_image(path).is_some())
            .map(str::to_owned);
        Ok((
            Panel {
                id: serial.to_owned(),
                width,
                height,
                host: ip.to_string(),
                battery,
                version,
                image,
            },
            name,
        ))
    }
}

fn valid_mac(mac: &str) -> bool {
    let mut hex_digits = 0;
    for byte in mac.trim().bytes() {
        match byte {
            b'0'..=b'9' | b'A'..=b'F' | b'a'..=b'f' => hex_digits += 1,
            b':' | b'-' => {}
            _ => return false,
        }
    }
    hex_digits == 12
}

fn portrait_dimensions(width: u32, height: u32) -> Result<(u32, u32), String> {
    let short = width.min(height);
    let long = width.max(height);
    if short == 0 || short == long || long > MAX_PANEL_DIMENSION {
        return Err("Invalid BLOOMIN8 panel dimensions".into());
    }
    Ok((short, long))
}

#[derive(Serialize)]
struct PullSettings<'a> {
    upstream_on: bool,
    upstream_url: &'a str,
    token: &'a str,
    cron_time: String,
}

impl<'a> PullSettings<'a> {
    fn new(origin: &'a str, token: &'a str, first_wake: &str) -> Result<Self, String> {
        if token.is_empty()
            || token.len() > 256
            || !token
                .bytes()
                .all(|byte| matches!(byte, b'-' | b'_' | b'.') || byte.is_ascii_alphanumeric())
        {
            return Err("Invalid frame enrollment token".into());
        }
        let wake = crate::timestamps::parse(first_wake)
            .map_err(|_| "Provide the first wake in ISO 8601 format")?;
        if wake.as_second() <= Timestamp::now().as_second() {
            return Err("The first wake must be in the future".into());
        }
        Ok(Self {
            upstream_on: true,
            upstream_url: origin,
            token,
            cron_time: crate::timestamps::stamp(wake),
        })
    }
}

#[derive(Deserialize)]
struct PullSettingsResponse {
    upstream_on: bool,
}
