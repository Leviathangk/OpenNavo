// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust `/var/run/usbmuxd` binary/plist protocol client, USB 2.0 slow-cable diagnostics,
//! and arg-array-only lockdown/device service helpers (never invokes a shell).

use crate::{AppError, iphone::types::*};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const USBMUXD_SOCKET: &str = "/var/run/usbmuxd";
pub const HELPER_TIMEOUT_DEFAULT: Duration = Duration::from_secs(25);
pub const HELPER_TIMEOUT_TRANSFER: Duration = Duration::from_secs(600);
pub const HELPER_TIMEOUT_BACKUP: Duration = Duration::from_secs(3600);
const USBMUX_VERSION_PLIST: u32 = 1;
const USBMUX_MESSAGE_PLIST: u32 = 8;

/// Raw device record returned by macOS `/var/run/usbmuxd` `ListDevices`.
#[derive(Debug, Clone)]
pub struct UsbmuxDevice {
    pub device_id: u32,
    pub serial_number: String,
    pub connection_type: String,
    pub connection_speed: Option<u32>,
    pub product_id: Option<u32>,
}

/// Encode a `usbmuxd` v1 XML-plist framed packet (`length`, `version`, `msg_type`, `tag`, `payload`).
pub fn encode_usbmux_plist_packet(tag: u32, payload: &plist::Value) -> Result<Vec<u8>, AppError> {
    let mut xml = Vec::new();
    plist::to_writer_xml(&mut xml, payload).map_err(|e| {
        AppError::new("E_INVALID_ARG", "usbmux_plist_encode").with_detail(e.to_string())
    })?;
    let total_len = (16 + xml.len()) as u32;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_le_bytes());
    frame.extend_from_slice(&USBMUX_VERSION_PLIST.to_le_bytes());
    frame.extend_from_slice(&USBMUX_MESSAGE_PLIST.to_le_bytes());
    frame.extend_from_slice(&tag.to_le_bytes());
    frame.extend_from_slice(&xml);
    Ok(frame)
}

/// Decode a `usbmuxd` v1 XML-plist framed response from a stream.
pub fn read_usbmux_plist_packet<R: Read>(reader: &mut R) -> Result<(u32, plist::Value), AppError> {
    let mut header = [0u8; 16];
    reader.read_exact(&mut header)?;
    let total_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let tag = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    if !(16..=8 * 1024 * 1024).contains(&total_len) {
        return Err(AppError::new("E_INVALID_ARG", "usbmux_packet_size"));
    }
    let mut body = vec![0u8; total_len - 16];
    reader.read_exact(&mut body)?;
    let value = plist::from_bytes(&body).map_err(|e| {
        AppError::new("E_INVALID_ARG", "usbmux_plist_decode").with_detail(e.to_string())
    })?;
    Ok((tag, value))
}

/// Encode an Apple `lockdownd` / service 4-byte big-endian length-prefixed plist frame.
pub fn encode_lockdown_packet(payload: &plist::Value) -> Result<Vec<u8>, AppError> {
    let mut xml = Vec::new();
    plist::to_writer_xml(&mut xml, payload).map_err(|e| {
        AppError::new("E_INVALID_ARG", "lockdown_encode").with_detail(e.to_string())
    })?;
    let mut out = Vec::with_capacity(4 + xml.len());
    out.extend_from_slice(&(xml.len() as u32).to_be_bytes());
    out.extend_from_slice(&xml);
    Ok(out)
}

pub fn decode_lockdown_packet<R: Read>(reader: &mut R) -> Result<plist::Value, AppError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > 16 * 1024 * 1024 {
        return Err(AppError::new("E_INVALID_ARG", "lockdown_packet_size"));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    plist::from_bytes(&body)
        .map_err(|e| AppError::new("E_INVALID_ARG", "lockdown_decode").with_detail(e.to_string()))
}

/// Query macOS `/var/run/usbmuxd` directly for attached USB and paired Wi-Fi iOS devices.
pub fn list_usbmux_devices() -> Result<Vec<UsbmuxDevice>, AppError> {
    if !Path::new(USBMUXD_SOCKET).exists() {
        return Ok(Vec::new());
    }
    let mut stream = UnixStream::connect(USBMUXD_SOCKET)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let mut req = plist::Dictionary::new();
    req.insert(
        "MessageType".into(),
        plist::Value::String("ListDevices".into()),
    );
    req.insert("ProgName".into(), plist::Value::String("OpenNavo".into()));
    req.insert(
        "ClientVersionString".into(),
        plist::Value::String("1.0".into()),
    );

    let frame = encode_usbmux_plist_packet(1, &plist::Value::Dictionary(req))?;
    stream.write_all(&frame)?;
    let (_, resp) = read_usbmux_plist_packet(&mut stream)?;

    let mut devices = Vec::new();
    if let Some(list) = resp
        .as_dictionary()
        .and_then(|d| d.get("DeviceList"))
        .and_then(|v| v.as_array())
    {
        for entry in list {
            let Some(dict) = entry.as_dictionary() else {
                continue;
            };
            let device_id = dict
                .get("DeviceID")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0) as u32;
            let Some(props) = dict.get("Properties").and_then(|v| v.as_dictionary()) else {
                continue;
            };
            let Some(serial) = props.get("SerialNumber").and_then(|v| v.as_string()) else {
                continue;
            };
            let connection_type = props
                .get("ConnectionType")
                .and_then(|v| v.as_string())
                .unwrap_or("USB")
                .to_owned();
            let connection_speed = props
                .get("ConnectionSpeed")
                .and_then(|v| v.as_unsigned_integer())
                .map(|bps| (bps / 1_000_000) as u32);
            let product_id = props
                .get("ProductID")
                .and_then(|v| v.as_unsigned_integer())
                .map(|p| p as u32);
            devices.push(UsbmuxDevice {
                device_id,
                serial_number: serial.to_owned(),
                connection_type,
                connection_speed,
                product_id,
            });
        }
    }
    Ok(devices)
}

/// Parsed pair record returned by `/var/run/usbmuxd` `ReadPairRecord`.
#[derive(Clone)]
pub struct PairRecord {
    pub host_id: String,
    pub system_buid: String,
    pub host_certificate: Vec<u8>,
    pub host_private_key: Vec<u8>,
    pub device_certificate: Vec<u8>,
}

/// Request and decode a pair record through `usbmuxd` (`ReadPairRecord`) — requires zero root permissions.
pub fn read_pair_record(udid: &str) -> Option<PairRecord> {
    let mut stream = UnixStream::connect(USBMUXD_SOCKET).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut req = plist::Dictionary::new();
    req.insert(
        "MessageType".into(),
        plist::Value::String("ReadPairRecord".into()),
    );
    req.insert("PairRecordID".into(), plist::Value::String(udid.to_owned()));
    req.insert("ProgName".into(), plist::Value::String("OpenNavo".into()));
    let frame = encode_usbmux_plist_packet(2, &plist::Value::Dictionary(req)).ok()?;
    stream.write_all(&frame).ok()?;
    let (_, resp) = read_usbmux_plist_packet(&mut stream).ok()?;
    let raw = resp
        .as_dictionary()?
        .get("PairRecordData")?
        .as_data()
        .filter(|b| !b.is_empty())?;
    let dict = plist::from_bytes::<plist::Value>(raw)
        .ok()?
        .into_dictionary()?;
    Some(PairRecord {
        host_id: dict.get("HostID")?.as_string()?.to_owned(),
        system_buid: dict.get("SystemBUID")?.as_string()?.to_owned(),
        host_certificate: dict.get("HostCertificate")?.as_data()?.to_vec(),
        host_private_key: dict.get("HostPrivateKey")?.as_data()?.to_vec(),
        device_certificate: dict.get("DeviceCertificate")?.as_data()?.to_vec(),
    })
}

/// Check whether `usbmuxd` holds a pair record for `udid` — requires zero root permissions.
pub fn has_pair_record(udid: &str) -> bool {
    read_pair_record(udid).is_some()
}

/// Verifies the peer TLS certificate by pinning exact DER equality against the paired device's
/// `DeviceCertificate` from `usbmuxd` (`ReadPairRecord`). Apple device certificates are self-signed
/// by the pair record's root CA and carry no DNS SAN.
#[derive(Debug)]
struct PinnedDeviceCertVerifier {
    expected_device_cert: rustls_pki_types::CertificateDer<'static>,
    provider: std::sync::Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedDeviceCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected_device_cert.as_ref() {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_pair_tls_config(pair: &PairRecord) -> Option<std::sync::Arc<rustls::ClientConfig>> {
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    let host_cert = CertificateDer::from_pem_slice(&pair.host_certificate).ok()?;
    let host_key = PrivateKeyDer::from_pem_slice(&pair.host_private_key).ok()?;
    let device_cert = CertificateDer::from_pem_slice(&pair.device_certificate).ok()?;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let verifier = std::sync::Arc::new(PinnedDeviceCertVerifier {
        expected_device_cert: device_cert,
        provider: provider.clone(),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![host_cert], host_key)
        .ok()?;
    Some(std::sync::Arc::new(config))
}

/// Framed plist RPC stream over a plain or TLS-wrapped `usbmuxd` device service connection.
pub enum LockdownServiceStream {
    Plain(UnixStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, UnixStream>>),
}

impl LockdownServiceStream {
    fn wrap_tls(
        stream: UnixStream,
        tls_config: std::sync::Arc<rustls::ClientConfig>,
    ) -> Option<Self> {
        let server_name = rustls_pki_types::ServerName::try_from("localhost").ok()?;
        let conn = rustls::ClientConnection::new(tls_config, server_name).ok()?;
        let mut owned = rustls::StreamOwned::new(conn, stream);
        while owned.conn.is_handshaking() {
            owned.conn.complete_io(&mut owned.sock).ok()?;
        }
        Some(Self::Tls(Box::new(owned)))
    }

    pub fn set_timeouts(&mut self, read: Duration, write: Duration) {
        let sock = match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &mut s.sock,
        };
        let _ = sock.set_read_timeout(Some(read));
        let _ = sock.set_write_timeout(Some(write));
    }

    pub fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.write_all(buf),
            Self::Tls(s) => s.write_all(buf),
        }
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }

    pub fn read_exact(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.read_exact(buf),
            Self::Tls(s) => s.read_exact(buf),
        }
    }

    pub fn rpc(&mut self, payload: &plist::Value) -> Result<plist::Value, AppError> {
        let frame = encode_lockdown_packet(payload)?;
        self.write_all(&frame)?;
        self.flush()?;
        match self {
            Self::Plain(s) => decode_lockdown_packet(s),
            Self::Tls(s) => decode_lockdown_packet(s),
        }
    }
}

const AFC_MAGIC: &[u8; 8] = b"CFA6LPAA";
const AFC_HEADER_LEN: usize = 40;
const AFC_OP_STATUS: u64 = 0x0000_0001;
const AFC_OP_DATA: u64 = 0x0000_0002;
const AFC_OP_READ_DIR: u64 = 0x0000_0003;
const AFC_OP_GET_FILE_INFO: u64 = 0x0000_000A;
const AFC_OP_FILE_OPEN: u64 = 0x0000_000D;
const AFC_OP_FILE_OPEN_RES: u64 = 0x0000_000E;
const AFC_OP_FILE_READ: u64 = 0x0000_000F;
const AFC_OP_FILE_CLOSE: u64 = 0x0000_0014;
const AFC_FOPEN_RDONLY: u64 = 1;
const AFC_READ_CHUNK_BYTES: usize = 256 * 1024;
const MAX_AFC_PACKET_BODY: usize = 4 * 1024 * 1024;

/// Parsed metadata for a single AFC entry (`st_size`, `st_mtime`/`st_birthtime`, `st_ifmt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfcFileInfo {
    pub size_bytes: u64,
    pub modified_at: i64,
    pub is_dir: bool,
    pub is_reg: bool,
}

/// Normalize AFC timestamps from nanoseconds (when > 1e12) to Unix seconds.
pub fn normalize_afc_mtime(raw: i64) -> i64 {
    if raw > 1_000_000_000_000 {
        raw / 1_000_000_000
    } else {
        raw
    }
}

/// Persistent read-only Apple File Conduit (`com.apple.afc`, `house_arrest`,
/// `crashreportcopymobile`) client over a single `LockdownServiceStream`, avoiding per-file
/// `afcclient` subprocess spawns.
pub struct AfcClient {
    stream: Option<LockdownServiceStream>,
    packet_num: u64,
}

impl AfcClient {
    pub fn new(stream: LockdownServiceStream) -> Self {
        Self {
            stream: Some(stream),
            packet_num: 0,
        }
    }

    pub fn is_alive(&self) -> bool {
        self.stream.is_some()
    }

    fn poison(&mut self) {
        self.stream = None;
    }

    fn send_packet(&mut self, op: u64, header_payload: &[u8]) -> Result<(), AppError> {
        let Some(stream) = self.stream.as_mut() else {
            return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_stream_closed"));
        };
        self.packet_num = self.packet_num.saturating_add(1);
        let this_len = (AFC_HEADER_LEN + header_payload.len()) as u64;
        let mut frame = Vec::with_capacity(this_len as usize);
        frame.extend_from_slice(AFC_MAGIC);
        frame.extend_from_slice(&this_len.to_le_bytes());
        frame.extend_from_slice(&this_len.to_le_bytes());
        frame.extend_from_slice(&self.packet_num.to_le_bytes());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(header_payload);
        if let Err(err) = stream.write_all(&frame).and_then(|()| stream.flush()) {
            self.poison();
            return Err(err.into());
        }
        Ok(())
    }

    /// Receive and validate a single AFC response packet, checking `packet_num == self.packet_num`
    /// and splitting `header_payload` (`this_len - 40`) from `data_payload` (`entire_len - this_len`).
    fn recv_packet(&mut self) -> Result<(u64, Vec<u8>, Vec<u8>), AppError> {
        let Some(stream) = self.stream.as_mut() else {
            return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_stream_closed"));
        };
        let mut hdr = [0u8; AFC_HEADER_LEN];
        if let Err(err) = stream.read_exact(&mut hdr) {
            self.poison();
            return Err(err.into());
        }
        if &hdr[0..8] != AFC_MAGIC {
            self.poison();
            return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_bad_magic"));
        }
        let entire_len = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let this_len = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
        let packet_num = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
        let op = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
        if packet_num != self.packet_num {
            self.poison();
            return Err(AppError::new(
                "E_IPHONE_PROTOCOL",
                "afc_packet_num_mismatch",
            ));
        }
        if this_len < AFC_HEADER_LEN as u64 || entire_len < this_len {
            self.poison();
            return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_bad_lengths"));
        }
        let header_payload_len = (this_len - AFC_HEADER_LEN as u64) as usize;
        let data_payload_len = (entire_len - this_len) as usize;
        if header_payload_len.saturating_add(data_payload_len) > MAX_AFC_PACKET_BODY {
            self.poison();
            return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_packet_too_large"));
        }
        let mut header_payload = vec![0u8; header_payload_len];
        if header_payload_len > 0
            && let Err(err) = stream.read_exact(&mut header_payload)
        {
            self.poison();
            return Err(err.into());
        }
        let mut data_payload = vec![0u8; data_payload_len];
        if data_payload_len > 0
            && let Err(err) = stream.read_exact(&mut data_payload)
        {
            self.poison();
            return Err(err.into());
        }
        Ok((op, header_payload, data_payload))
    }

    /// List entries inside an AFC directory; returns `Ok(None)` when the path does not exist or is unreadable.
    pub fn read_dir(&mut self, path: &str) -> Result<Option<Vec<String>>, AppError> {
        if path.contains('\0') {
            return Ok(None);
        }
        let mut payload = Vec::with_capacity(path.len() + 1);
        payload.extend_from_slice(path.as_bytes());
        payload.push(0);
        self.send_packet(AFC_OP_READ_DIR, &payload)?;
        let (op, _hdr_payload, data_payload) = self.recv_packet()?;
        match op {
            AFC_OP_DATA => {
                let entries = data_payload
                    .split(|&b| b == 0)
                    .filter_map(|s| std::str::from_utf8(s).ok())
                    .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                    .map(str::to_owned)
                    .collect();
                Ok(Some(entries))
            }
            AFC_OP_STATUS => Ok(None),
            _ => {
                self.poison();
                Err(AppError::new("E_IPHONE_PROTOCOL", "afc_unexpected_op"))
            }
        }
    }

    /// Read AFC file metadata (`st_size`, `st_ifmt`, `st_mtime`/`st_birthtime`) over the active
    /// persistent session (`AFC_OP_GET_FILE_INFO`). Protocol-level `AFC_OP_STATUS` errors (such as
    /// missing file or permission denied) return `Err` without poisoning the stream.
    pub fn get_file_info(&mut self, path: &str) -> Result<AfcFileInfo, AppError> {
        if path.is_empty() || path.contains('\0') {
            return Err(AppError::new("E_INVALID_ARG", "afc_invalid_path"));
        }
        let mut payload = Vec::with_capacity(path.len() + 1);
        payload.extend_from_slice(path.as_bytes());
        payload.push(0);
        self.send_packet(AFC_OP_GET_FILE_INFO, &payload)?;
        let (op, hdr_payload, data_payload) = self.recv_packet()?;
        match op {
            AFC_OP_DATA => {
                let trimmed = data_payload.strip_suffix(&[0]).unwrap_or(&data_payload);
                let mut size_bytes: Option<u64> = None;
                let mut modified_at: i64 = 0;
                let mut birthtime: i64 = 0;
                let mut ifmt = String::new();
                let mut iter = trimmed.split(|&b| b == 0);
                while let Some(k_bytes) = iter.next() {
                    if k_bytes.is_empty() {
                        break;
                    }
                    let Some(v_bytes) = iter.next() else {
                        break;
                    };
                    let Ok(k) = std::str::from_utf8(k_bytes) else {
                        continue;
                    };
                    let Ok(v) = std::str::from_utf8(v_bytes) else {
                        continue;
                    };
                    match k {
                        "st_size" => size_bytes = v.trim().parse::<u64>().ok(),
                        "st_ifmt" => ifmt = v.trim().to_owned(),
                        "st_mtime" => {
                            if let Ok(n) = v.trim().parse::<i64>() {
                                modified_at = normalize_afc_mtime(n);
                            }
                        }
                        "st_birthtime" => {
                            if birthtime == 0
                                && let Ok(n) = v.trim().parse::<i64>()
                            {
                                birthtime = normalize_afc_mtime(n);
                            }
                        }
                        _ => {}
                    }
                }
                if modified_at == 0 && birthtime > 0 {
                    modified_at = birthtime;
                }
                if size_bytes.is_none() && ifmt.is_empty() {
                    return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_info_incomplete"));
                }
                Ok(AfcFileInfo {
                    size_bytes: size_bytes.unwrap_or(0),
                    modified_at,
                    is_dir: ifmt == "S_IFDIR",
                    is_reg: ifmt.is_empty() || ifmt == "S_IFREG",
                })
            }
            AFC_OP_STATUS => {
                let status = if hdr_payload.len() >= 8 {
                    u64::from_le_bytes(hdr_payload[0..8].try_into().unwrap())
                } else {
                    1
                };
                Err(AppError::new("E_IPHONE_PROTOCOL", "afc_info_status")
                    .with_detail(status.to_string()))
            }
            _ => {
                self.poison();
                Err(AppError::new("E_IPHONE_PROTOCOL", "afc_info_unexpected_op"))
            }
        }
    }

    fn close_handle(&mut self, handle: u64) {
        if self
            .send_packet(AFC_OP_FILE_CLOSE, &handle.to_le_bytes())
            .is_ok()
        {
            let _ = self.recv_packet();
        }
    }

    /// Stream an AFC file into `out`, enforcing a hard `max_bytes` cap and always closing the remote handle.
    /// Returns `Ok(Some(bytes_written))` on complete read, `Ok(None)` if missing or larger than `max_bytes`.
    pub fn read_file_to_writer<W: Write>(
        &mut self,
        path: &str,
        max_bytes: u64,
        out: &mut W,
    ) -> Result<Option<u64>, AppError> {
        if path.contains('\0') || max_bytes == 0 {
            return Ok(None);
        }
        let mut open_payload = Vec::with_capacity(8 + path.len() + 1);
        open_payload.extend_from_slice(&AFC_FOPEN_RDONLY.to_le_bytes());
        open_payload.extend_from_slice(path.as_bytes());
        open_payload.push(0);
        self.send_packet(AFC_OP_FILE_OPEN, &open_payload)?;
        let (open_op, open_hdr, _open_data) = self.recv_packet()?;
        let handle = match open_op {
            AFC_OP_FILE_OPEN_RES if open_hdr.len() >= 8 => {
                u64::from_le_bytes(open_hdr[0..8].try_into().unwrap())
            }
            AFC_OP_STATUS => return Ok(None),
            _ => {
                self.poison();
                return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_open_unexpected_op"));
            }
        };

        let mut total = 0u64;
        let result = loop {
            let remaining = max_bytes.saturating_sub(total).saturating_add(1);
            let ask = remaining.min(AFC_READ_CHUNK_BYTES as u64);
            let mut req = [0u8; 16];
            req[0..8].copy_from_slice(&handle.to_le_bytes());
            req[8..16].copy_from_slice(&ask.to_le_bytes());
            self.send_packet(AFC_OP_FILE_READ, &req)?;
            let (op, hdr_payload, data_payload) = self.recv_packet()?;
            match op {
                AFC_OP_DATA => {
                    if data_payload.is_empty() {
                        break Ok(Some(total));
                    }
                    total = total.saturating_add(data_payload.len() as u64);
                    if total > max_bytes {
                        break Ok(None);
                    }
                    if let Err(err) = out.write_all(&data_payload) {
                        break Err(err.into());
                    }
                }
                AFC_OP_STATUS => {
                    let status = if hdr_payload.len() >= 8 {
                        u64::from_le_bytes(hdr_payload[0..8].try_into().unwrap())
                    } else {
                        1
                    };
                    if status == 0 {
                        break Ok(Some(total));
                    }
                    break Ok(None);
                }
                _ => {
                    self.poison();
                    return Err(AppError::new("E_IPHONE_PROTOCOL", "afc_read_unexpected_op"));
                }
            }
        };

        self.close_handle(handle);
        result
    }

    pub fn read_file_bytes(
        &mut self,
        path: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, AppError> {
        let mut buf = Vec::new();
        match self.read_file_to_writer(path, max_bytes as u64, &mut buf)? {
            Some(_) => Ok(Some(buf)),
            None => Ok(None),
        }
    }
}

const MAX_SPRINGBOARD_ICON_BYTES: usize = 2 * 1024 * 1024;

/// Validate that `bytes` carries a standard PNG header within a safe icon size bound.
pub fn is_valid_png_icon(bytes: &[u8]) -> bool {
    bytes.len() >= 24
        && bytes.len() <= MAX_SPRINGBOARD_ICON_BYTES
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Request a single app's home-screen icon PNG over an open `com.apple.springboardservices` stream.
/// Returns `Ok(None)` when SpringBoard has no PNG for `bundle_id` or returns invalid bytes, and
/// `Err(_)` on transport/protocol failure so callers can abandon the stream cleanly.
pub fn fetch_springboard_icon_png(
    stream: &mut LockdownServiceStream,
    bundle_id: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    let mut req = plist::Dictionary::new();
    req.insert(
        "command".into(),
        plist::Value::String("getIconPNGData".into()),
    );
    req.insert(
        "bundleId".into(),
        plist::Value::String(bundle_id.to_owned()),
    );
    let resp = stream.rpc(&plist::Value::Dictionary(req))?;
    let Some(data) = resp
        .as_dictionary()
        .and_then(|d| d.get("pngData"))
        .and_then(|v| v.as_data())
    else {
        return Ok(None);
    };
    if !is_valid_png_icon(data) {
        return Ok(None);
    }
    Ok(Some(data.to_vec()))
}

/// Authenticated TLS `lockdownd` session directly over `/var/run/usbmuxd` (zero subprocesses,
/// works even on Macs without Homebrew `libimobiledevice` installed).
pub struct LockdownTlsSession {
    device_id: u32,
    session_id: Option<String>,
    tls_config: std::sync::Arc<rustls::ClientConfig>,
    /// `None` once any transport error/timeout or protocol desync occurs so a poisoned stream is
    /// closed immediately and can never hand a late reply to a subsequent request.
    stream: Option<LockdownServiceStream>,
}

impl LockdownTlsSession {
    pub fn connect(device_id: u32, udid: &str) -> Option<Self> {
        let pair = read_pair_record(udid)?;
        let tls_config = build_pair_tls_config(&pair)?;
        let mut raw = connect_usbmux_port(device_id, 62078).ok()?;
        let _ = raw.set_read_timeout(Some(Duration::from_secs(4)));
        let _ = raw.set_write_timeout(Some(Duration::from_secs(4)));

        let mut req = plist::Dictionary::new();
        req.insert(
            "Request".into(),
            plist::Value::String("StartSession".into()),
        );
        req.insert("Label".into(), plist::Value::String("OpenNavo".into()));
        req.insert("HostID".into(), plist::Value::String(pair.host_id));
        req.insert("SystemBUID".into(), plist::Value::String(pair.system_buid));
        let frame = encode_lockdown_packet(&plist::Value::Dictionary(req)).ok()?;
        raw.write_all(&frame).ok()?;
        let resp = decode_lockdown_packet(&mut raw).ok()?;
        let dict = resp.as_dictionary()?;
        if dict.get("Error").is_some() {
            return None;
        }
        let session_id = dict
            .get("SessionID")
            .and_then(|v| v.as_string())
            .map(str::to_owned);
        let enable_ssl = dict
            .get("EnableSessionSSL")
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);
        let stream = if enable_ssl {
            LockdownServiceStream::wrap_tls(raw, tls_config.clone())?
        } else {
            LockdownServiceStream::Plain(raw)
        };
        Some(Self {
            device_id,
            session_id,
            tls_config,
            stream: Some(stream),
        })
    }

    pub fn is_alive(&self) -> bool {
        self.stream.is_some()
    }

    /// Discard the underlying socket immediately so a timed-out or malformed RPC can never
    /// leave unread bytes that corrupt a later request's response.
    fn poison(&mut self) {
        self.session_id = None;
        self.stream = None;
    }

    fn rpc_checked(
        &mut self,
        req: &plist::Value,
        expected_request: &str,
        expected_domain: Option<&str>,
        expected_key: Option<&str>,
        timeout: Duration,
    ) -> Option<plist::Dictionary> {
        let resp = {
            let stream = self.stream.as_mut()?;
            stream.set_timeouts(timeout, Duration::from_secs(4));
            stream.rpc(req)
        };
        let Ok(val) = resp else {
            self.poison();
            return None;
        };
        let Some(dict) = val.into_dictionary() else {
            self.poison();
            return None;
        };
        // Defense in depth: if lockdownd echoed Request/Domain/Key and any disagrees with what we
        // asked for, treat the stream as desynced and abandon it immediately.
        if dict
            .get("Request")
            .and_then(|v| v.as_string())
            .is_some_and(|r| r != expected_request)
            || expected_domain.is_some_and(|d| {
                dict.get("Domain")
                    .and_then(|v| v.as_string())
                    .is_some_and(|rd| rd != d)
            })
            || expected_key.is_some_and(|k| {
                dict.get("Key")
                    .and_then(|v| v.as_string())
                    .is_some_and(|rk| rk != k)
            })
        {
            self.poison();
            return None;
        }
        Some(dict)
    }

    pub fn get_value(
        &mut self,
        domain: Option<&str>,
        key: Option<&str>,
        timeout: Duration,
    ) -> Option<plist::Value> {
        let mut req = plist::Dictionary::new();
        req.insert("Request".into(), plist::Value::String("GetValue".into()));
        req.insert("Label".into(), plist::Value::String("OpenNavo".into()));
        if let Some(d) = domain {
            req.insert("Domain".into(), plist::Value::String(d.to_owned()));
        }
        if let Some(k) = key {
            req.insert("Key".into(), plist::Value::String(k.to_owned()));
        }
        let dict = self.rpc_checked(
            &plist::Value::Dictionary(req),
            "GetValue",
            domain,
            key,
            timeout,
        )?;
        if dict.get("Error").is_some() {
            return None;
        }
        dict.get("Value").cloned()
    }

    pub fn start_service(&mut self, service: &str) -> Option<(u16, bool)> {
        let mut req = plist::Dictionary::new();
        req.insert(
            "Request".into(),
            plist::Value::String("StartService".into()),
        );
        req.insert("Label".into(), plist::Value::String("OpenNavo".into()));
        req.insert("Service".into(), plist::Value::String(service.to_owned()));
        let dict = self.rpc_checked(
            &plist::Value::Dictionary(req),
            "StartService",
            None,
            None,
            Duration::from_secs(5),
        )?;
        if dict.get("Error").is_some() {
            return None;
        }
        let port = dict.get("Port")?.as_unsigned_integer()? as u16;
        let enable_ssl = dict
            .get("EnableServiceSSL")
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);
        Some((port, enable_ssl))
    }

    pub fn connect_service(
        &mut self,
        service: &str,
        timeout: Duration,
    ) -> Option<LockdownServiceStream> {
        let (port, enable_ssl) = self.start_service(service)?;
        let raw = connect_usbmux_port(self.device_id, port).ok()?;
        let _ = raw.set_read_timeout(Some(timeout));
        let _ = raw.set_write_timeout(Some(Duration::from_secs(4)));
        let mut svc = if enable_ssl {
            LockdownServiceStream::wrap_tls(raw, self.tls_config.clone())?
        } else {
            LockdownServiceStream::Plain(raw)
        };
        svc.set_timeouts(timeout, Duration::from_secs(4));
        Some(svc)
    }

    /// Open a persistent AFC client over `com.apple.mobile.house_arrest` (`VendDocuments`) for an
    /// app's shared `Documents` container (zero subprocesses).
    pub fn connect_house_arrest_documents(
        &mut self,
        bundle_id: &str,
        timeout: Duration,
    ) -> Result<AfcClient, AppError> {
        let stream = self
            .connect_service("com.apple.mobile.house_arrest", timeout)
            .ok_or_else(|| AppError::new("E_IPHONE_PROTOCOL", "house_arrest_connect_failed"))?;
        vend_house_arrest_documents(stream, bundle_id)
    }

    /// Open a persistent read-only AFC client for iOS diagnostic crash logs
    /// (`com.apple.crashreportcopymobile`) after a best-effort `crashreportmover` nudge.
    pub fn connect_crash_reports(&mut self, timeout: Duration) -> Option<AfcClient> {
        if let Some(mut mover) =
            self.connect_service("com.apple.crashreportmover", Duration::from_secs(2))
        {
            let mut ping = [0u8; 4];
            let _ = mover.read_exact(&mut ping);
        }
        let stream = self.connect_service("com.apple.crashreportcopymobile", timeout)?;
        Some(AfcClient::new(stream))
    }
}

/// Complete the `com.apple.mobile.house_arrest` `VendDocuments` plist handshake and transition the
/// same stream into an [`AfcClient`] rooted at the app's file-sharing container.
pub fn vend_house_arrest_documents(
    mut stream: LockdownServiceStream,
    bundle_id: &str,
) -> Result<AfcClient, AppError> {
    let mut req = plist::Dictionary::new();
    req.insert(
        "Command".into(),
        plist::Value::String("VendDocuments".into()),
    );
    req.insert(
        "Identifier".into(),
        plist::Value::String(bundle_id.to_owned()),
    );
    let resp = stream.rpc(&plist::Value::Dictionary(req))?;
    let Some(dict) = resp.as_dictionary() else {
        return Err(AppError::new(
            "E_IPHONE_PROTOCOL",
            "house_arrest_unexpected_response",
        ));
    };
    if let Some(err_val) = dict.get("Error").and_then(|v| v.as_string()) {
        return Err(
            AppError::new("E_IPHONE_PROTOCOL", "house_arrest").with_detail(err_val.to_owned())
        );
    }
    if dict.get("Status").and_then(|v| v.as_string()) == Some("Complete") {
        return Ok(AfcClient::new(stream));
    }
    Err(AppError::new(
        "E_IPHONE_PROTOCOL",
        "house_arrest_unexpected_response",
    ))
}

impl Drop for LockdownTlsSession {
    fn drop(&mut self) {
        if let (Some(session_id), Some(mut stream)) = (self.session_id.take(), self.stream.take()) {
            let mut req = plist::Dictionary::new();
            req.insert("Request".into(), plist::Value::String("StopSession".into()));
            req.insert("Label".into(), plist::Value::String("OpenNavo".into()));
            req.insert("SessionID".into(), plist::Value::String(session_id));
            stream.set_timeouts(Duration::from_millis(500), Duration::from_millis(500));
            let _ = stream.rpc(&plist::Value::Dictionary(req));
        }
    }
}

/// Connect through `usbmuxd` to a TCP port on an attached device (e.g. `62078` for `lockdownd` or
/// custom ports for `iproxy`). Port is transmitted in network byte order (`u16::to_be`).
pub fn connect_usbmux_port(device_id: u32, device_port: u16) -> Result<UnixStream, AppError> {
    let mut stream = UnixStream::connect(USBMUXD_SOCKET)?;
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.set_write_timeout(Some(Duration::from_secs(4)))?;

    let mut req = plist::Dictionary::new();
    req.insert("MessageType".into(), plist::Value::String("Connect".into()));
    req.insert(
        "DeviceID".into(),
        plist::Value::Integer(i64::from(device_id).into()),
    );
    req.insert(
        "PortNumber".into(),
        plist::Value::Integer(i64::from(device_port.to_be()).into()),
    );
    req.insert("ProgName".into(), plist::Value::String("OpenNavo".into()));

    let frame = encode_usbmux_plist_packet(3, &plist::Value::Dictionary(req))?;
    stream.write_all(&frame)?;
    let (_, resp) = read_usbmux_plist_packet(&mut stream)?;
    let code = resp
        .as_dictionary()
        .and_then(|d| d.get("Number"))
        .and_then(|v| v.as_unsigned_integer())
        .unwrap_or(1);
    if code != 0 {
        return Err(AppError::new("E_IPHONE_PROTOCOL", "usbmux_connect_failed")
            .with_detail(format!("{code}")));
    }
    // Clear handshake timeouts so long-lived streams (e.g. TCP port forwarding) never drop after 4s.
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

/// Query unencrypted basic lockdown values (`DeviceName`, `ProductType`, `ProductVersion`, `BuildVersion`)
/// directly over `/var/run/usbmuxd` -> port `62078` (works even before TLS session upgrade!).
pub fn query_basic_lockdown(device_id: u32) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(mut stream) = connect_usbmux_port(device_id, 62078) else {
        return out;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));
    let mut req = plist::Dictionary::new();
    req.insert("Request".into(), plist::Value::String("GetValue".into()));
    req.insert("Label".into(), plist::Value::String("OpenNavo".into()));
    let Ok(frame) = encode_lockdown_packet(&plist::Value::Dictionary(req)) else {
        return out;
    };
    if stream.write_all(&frame).is_err() {
        return out;
    }
    if let Ok(resp) = decode_lockdown_packet(&mut stream)
        && let Some(vals) = resp
            .as_dictionary()
            .and_then(|d| d.get("Value"))
            .and_then(|v| v.as_dictionary())
    {
        for (k, v) in vals {
            if let Some(s) = v.as_string() {
                out.insert(k.clone(), s.to_owned());
            }
        }
    }
    out
}

/// Map Apple `ProductType` identifiers to human-readable model name, chip, and USB 3 (10 Gbps) capability.
pub fn model_specs(product_type: &str) -> (&'static str, &'static str, bool) {
    match product_type {
        "iPhone17,1" => ("iPhone 16 Pro", "A18 Pro", true),
        "iPhone17,2" => ("iPhone 16 Pro Max", "A18 Pro", true),
        "iPhone17,3" => ("iPhone 16", "A18", false),
        "iPhone17,4" => ("iPhone 16 Plus", "A18", false),
        "iPhone17,5" => ("iPhone 16e", "A18", false),
        "iPhone16,1" => ("iPhone 15 Pro", "A17 Pro", true),
        "iPhone16,2" => ("iPhone 15 Pro Max", "A17 Pro", true),
        "iPhone15,4" => ("iPhone 15", "A16 Bionic", false),
        "iPhone15,5" => ("iPhone 15 Plus", "A16 Bionic", false),
        "iPhone15,2" => ("iPhone 14 Pro", "A16 Bionic", false),
        "iPhone15,3" => ("iPhone 14 Pro Max", "A16 Bionic", false),
        "iPad16,1" | "iPad16,2" => ("iPad mini (A17 Pro)", "A17 Pro", true),
        "iPad16,3" | "iPad16,4" | "iPad16,5" | "iPad16,6" => ("iPad Pro (M4)", "Apple M4", true),
        _ if product_type.starts_with("iPad") => ("iPad", "Apple Silicon", false),
        _ => ("iPhone", "Apple Silicon", false),
    }
}

/// Determine USB link speed honestly:
/// - `>= 5000 Mbps` -> `Usb3Fast`
/// - `<= 480 Mbps` on a USB-3-capable device -> `Usb2Slow` (bottlenecked cable)
/// - `<= 480 Mbps` (or other < 5000 Mbps) on a USB 2.0 device -> `Usb2` (NEVER `Usb3Fast`!)
pub fn classify_usb_speed(
    connection: IphoneConnectionKind,
    speed_mbps: Option<u32>,
    supports_usb3: bool,
) -> IphoneUsbSpeed {
    match connection {
        IphoneConnectionKind::Wifi => IphoneUsbSpeed::Wifi,
        IphoneConnectionKind::OfflineBackup => IphoneUsbSpeed::Unknown,
        IphoneConnectionKind::Usb => match speed_mbps {
            Some(mbps) if mbps >= 5_000 => IphoneUsbSpeed::Usb3Fast,
            Some(mbps) if mbps <= 480 && supports_usb3 => IphoneUsbSpeed::Usb2Slow,
            Some(_) => IphoneUsbSpeed::Usb2,
            None => IphoneUsbSpeed::Unknown,
        },
    }
}

/// Locate an optional Homebrew/system helper executable in fixed safe search paths (never via shell).
pub fn find_safe_tool(name: &str) -> Option<PathBuf> {
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let p = Path::new(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Raw stdout/stderr/status returned by a fixed-argument helper process.
#[derive(Debug, Clone)]
pub struct HelperOutput {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
}

/// Build standard libimobiledevice CLI args (`-u <udid>` + optional `-n` for Wi-Fi network devices).
pub fn device_helper_args<'a>(udid: &'a str, network: bool, tail: &[&'a str]) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(tail.len() + 3);
    args.push("-u");
    args.push(udid);
    if network {
        args.push("-n");
    }
    args.extend_from_slice(tail);
    args
}

pub(crate) fn run_command_with_timeout(
    mut cmd: Command,
    tool: &str,
    timeout: Duration,
) -> Result<HelperOutput, AppError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(AppError::new("E_TIMEOUT", format!("tool_timeout:{tool}")));
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    Ok(HelperOutput {
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        success: status.success(),
    })
}

/// Run a safe fixed-argument helper tool (no shell) with an explicit timeout.
pub fn run_helper_output_with_timeout(
    tool: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<HelperOutput, AppError> {
    let bin = find_safe_tool(tool)
        .ok_or_else(|| AppError::new("E_NOT_FOUND", format!("tool_missing:{tool}")))?;
    let mut cmd = Command::new(bin);
    cmd.args(args);
    run_command_with_timeout(cmd, tool, timeout)
}

/// Run a safe fixed-argument helper tool (no shell) with the default probe/list timeout.
pub fn run_helper_output(tool: &str, args: &[&str]) -> Result<HelperOutput, AppError> {
    run_helper_output_with_timeout(tool, args, HELPER_TIMEOUT_DEFAULT)
}

/// Run a safe fixed-argument helper tool (no shell) with an explicit timeout and return stdout on success.
pub fn run_helper_arg_array_with_timeout(
    tool: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, AppError> {
    let out = run_helper_output_with_timeout(tool, args, timeout)?;
    if !out.success {
        let detail = if out.stderr.trim().is_empty() {
            out.stdout.trim().to_owned()
        } else {
            out.stderr.trim().to_owned()
        };
        return Err(AppError::new("E_IPHONE_PROTOCOL", tool).with_detail(detail));
    }
    Ok(out.stdout)
}

/// Run a safe fixed-argument helper tool (no shell) and return stdout when it succeeds.
pub fn run_helper_arg_array(tool: &str, args: &[&str]) -> Result<String, AppError> {
    run_helper_arg_array_with_timeout(tool, args, HELPER_TIMEOUT_DEFAULT)
}

/// Validate a UDID string before passing it to any socket protocol or helper argument array.
pub fn validate_udid(udid: &str) -> Result<(), AppError> {
    let valid = !udid.is_empty()
        && udid.len() <= 64
        && udid.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !valid {
        return Err(AppError::new("E_INVALID_ARG", "invalid_udid"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn usbmux_and_lockdown_packet_roundtrip() {
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "MessageType".into(),
            plist::Value::String("ListDevices".into()),
        );
        let value = plist::Value::Dictionary(dict);

        let frame = encode_usbmux_plist_packet(42, &value).unwrap();
        let (tag, decoded) = read_usbmux_plist_packet(&mut Cursor::new(frame)).unwrap();
        assert_eq!(tag, 42);
        assert_eq!(
            decoded
                .as_dictionary()
                .and_then(|d| d.get("MessageType"))
                .and_then(|v| v.as_string()),
            Some("ListDevices")
        );

        let lframe = encode_lockdown_packet(&value).unwrap();
        let ldecoded = decode_lockdown_packet(&mut Cursor::new(lframe)).unwrap();
        assert_eq!(ldecoded, value);
    }

    #[test]
    fn usb2_slow_cable_detection_flags_pro_models() {
        let (name, chip, usb3) = model_specs("iPhone17,1");
        assert_eq!(name, "iPhone 16 Pro");
        assert_eq!(chip, "A18 Pro");
        assert!(usb3);
        assert_eq!(
            classify_usb_speed(IphoneConnectionKind::Usb, Some(480), usb3),
            IphoneUsbSpeed::Usb2Slow
        );
        assert_eq!(
            classify_usb_speed(IphoneConnectionKind::Usb, Some(10_000), usb3),
            IphoneUsbSpeed::Usb3Fast
        );
        // Non-Pro USB 2.0 device at 480 Mbps must classify as Usb2, never Usb3Fast!
        let (_, _, non_pro_usb3) = model_specs("iPhone17,3");
        assert!(!non_pro_usb3);
        assert_eq!(
            classify_usb_speed(IphoneConnectionKind::Usb, Some(480), non_pro_usb3),
            IphoneUsbSpeed::Usb2
        );
        assert_eq!(
            classify_usb_speed(IphoneConnectionKind::Usb, None, non_pro_usb3),
            IphoneUsbSpeed::Unknown
        );
    }

    #[test]
    fn udid_validation_rejects_shell_metacharacters() {
        assert!(validate_udid("00008140-001A2B3C4D5E6F00").is_ok());
        assert!(validate_udid("abc; rm -rf /").is_err());
        assert!(validate_udid("../etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_hung_process_and_returns_e_timeout() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("5");
        let start = Instant::now();
        let err = run_command_with_timeout(cmd, "sleep", Duration::from_millis(120)).unwrap_err();
        assert_eq!(err.code, "E_TIMEOUT");
        assert_eq!(err.message, "tool_timeout:sleep");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn lockdown_session_poisons_on_timeout_and_never_misreads_late_reply() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let tls_config = std::sync::Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth(),
        );
        let mut session = LockdownTlsSession {
            device_id: 1,
            session_id: Some("test-session".into()),
            tls_config,
            stream: Some(LockdownServiceStream::Plain(client)),
        };

        // Server receives request #1 (`TotalDiskCapacity`), stalls past timeout, then sends its
        // late reply (512 GB) — the poisoned session must NEVER return that reply to request #2.
        let handle = std::thread::spawn(move || {
            let req = decode_lockdown_packet(&mut server).unwrap();
            assert_eq!(
                req.as_dictionary()
                    .and_then(|d| d.get("Key"))
                    .and_then(|v| v.as_string()),
                Some("TotalDiskCapacity")
            );
            std::thread::sleep(Duration::from_millis(160));
            let mut late = plist::Dictionary::new();
            late.insert("Request".into(), plist::Value::String("GetValue".into()));
            late.insert(
                "Domain".into(),
                plist::Value::String("com.apple.disk_usage".into()),
            );
            late.insert(
                "Key".into(),
                plist::Value::String("TotalDiskCapacity".into()),
            );
            late.insert(
                "Value".into(),
                plist::Value::Integer(512_000_000_000_u64.into()),
            );
            let frame = encode_lockdown_packet(&plist::Value::Dictionary(late)).unwrap();
            let _ = server.write_all(&frame);
        });

        let first = session.get_value(
            Some("com.apple.disk_usage"),
            Some("TotalDiskCapacity"),
            Duration::from_millis(60),
        );
        assert!(first.is_none());
        assert!(!session.is_alive());

        handle.join().unwrap();

        let second = session.get_value(
            Some("com.apple.disk_usage"),
            Some("AmountDataAvailable"),
            Duration::from_millis(200),
        );
        assert!(second.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn lockdown_session_rejects_and_poisons_on_mismatched_key_reply() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let tls_config = std::sync::Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth(),
        );
        let mut session = LockdownTlsSession {
            device_id: 1,
            session_id: Some("test-session".into()),
            tls_config,
            stream: Some(LockdownServiceStream::Plain(client)),
        };

        let handle = std::thread::spawn(move || {
            let _ = decode_lockdown_packet(&mut server).unwrap();
            let mut wrong = plist::Dictionary::new();
            wrong.insert("Request".into(), plist::Value::String("GetValue".into()));
            wrong.insert(
                "Domain".into(),
                plist::Value::String("com.apple.disk_usage".into()),
            );
            wrong.insert(
                "Key".into(),
                plist::Value::String("TotalDiskCapacity".into()),
            );
            wrong.insert(
                "Value".into(),
                plist::Value::Integer(512_000_000_000_u64.into()),
            );
            let frame = encode_lockdown_packet(&plist::Value::Dictionary(wrong)).unwrap();
            server.write_all(&frame).unwrap();
        });

        let res = session.get_value(
            Some("com.apple.disk_usage"),
            Some("AmountDataAvailable"),
            Duration::from_secs(1),
        );
        assert!(res.is_none());
        assert!(!session.is_alive());
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn springboard_icon_rpc_validates_png_and_rejects_corrupt_payloads() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            // 1) Valid PNG response
            let req1 = decode_lockdown_packet(&mut server).unwrap();
            assert_eq!(
                req1.as_dictionary()
                    .and_then(|d| d.get("command"))
                    .and_then(|v| v.as_string()),
                Some("getIconPNGData")
            );
            assert_eq!(
                req1.as_dictionary()
                    .and_then(|d| d.get("bundleId"))
                    .and_then(|v| v.as_string()),
                Some("com.tencent.xin")
            );
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            png.extend_from_slice(&[0u8; 32]);
            let mut ok_resp = plist::Dictionary::new();
            ok_resp.insert("pngData".into(), plist::Value::Data(png));
            server
                .write_all(&encode_lockdown_packet(&plist::Value::Dictionary(ok_resp)).unwrap())
                .unwrap();

            // 2) Corrupt / non-PNG payload must return Ok(None)
            let _ = decode_lockdown_packet(&mut server).unwrap();
            let mut bad_resp = plist::Dictionary::new();
            bad_resp.insert(
                "pngData".into(),
                plist::Value::Data(b"<html>not a png</html>".to_vec()),
            );
            server
                .write_all(&encode_lockdown_packet(&plist::Value::Dictionary(bad_resp)).unwrap())
                .unwrap();
        });

        let mut stream = LockdownServiceStream::Plain(client);
        let first = fetch_springboard_icon_png(&mut stream, "com.tencent.xin").unwrap();
        assert!(first.is_some());
        assert!(is_valid_png_icon(first.as_deref().unwrap()));

        let second = fetch_springboard_icon_png(&mut stream, "com.invalid.app").unwrap();
        assert!(second.is_none());

        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn afc_client_reads_dir_and_files_over_stream_and_enforces_size_cap() {
        fn send_afc(
            stream: &mut UnixStream,
            num: u64,
            op: u64,
            header_payload: &[u8],
            data: &[u8],
        ) {
            let this_len = (AFC_HEADER_LEN + header_payload.len()) as u64;
            let entire_len = this_len + data.len() as u64;
            let mut buf = Vec::with_capacity(entire_len as usize);
            buf.extend_from_slice(AFC_MAGIC);
            buf.extend_from_slice(&entire_len.to_le_bytes());
            buf.extend_from_slice(&this_len.to_le_bytes());
            buf.extend_from_slice(&num.to_le_bytes());
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(header_payload);
            buf.extend_from_slice(data);
            stream.write_all(&buf).unwrap();
            stream.flush().unwrap();
        }
        fn recv_afc(stream: &mut UnixStream) -> (u64, u64, Vec<u8>) {
            let mut hdr = [0u8; AFC_HEADER_LEN];
            stream.read_exact(&mut hdr).unwrap();
            assert_eq!(&hdr[0..8], AFC_MAGIC);
            let entire_len = u64::from_le_bytes(hdr[8..16].try_into().unwrap()) as usize;
            let num = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
            let op = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
            let mut body = vec![0u8; entire_len - AFC_HEADER_LEN];
            stream.read_exact(&mut body).unwrap();
            (num, op, body)
        }

        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            // 1) READ_DIR
            let (n, op, body) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_READ_DIR);
            assert_eq!(body, b"/PhotoData/Thumbnails/V2/DCIM/100APPLE/IMG_1.PNG\0");
            send_afc(&mut server, n, AFC_OP_DATA, &[], b".\x00..\x005005.JPG\x00");

            // 2) FILE_OPEN + 2 chunks + EOF + FILE_CLOSE
            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_OPEN);
            send_afc(
                &mut server,
                n,
                AFC_OP_FILE_OPEN_RES,
                &7u64.to_le_bytes(),
                &[],
            );

            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_READ);
            send_afc(&mut server, n, AFC_OP_DATA, &[], b"hello ");

            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_READ);
            send_afc(&mut server, n, AFC_OP_DATA, &[], b"world");

            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_READ);
            send_afc(&mut server, n, AFC_OP_DATA, &[], &[]);

            let (n, op, body) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_CLOSE);
            assert_eq!(u64::from_le_bytes(body[0..8].try_into().unwrap()), 7);
            send_afc(&mut server, n, AFC_OP_STATUS, &0u64.to_le_bytes(), &[]);

            // 3) Oversized file exceeds cap -> returns None and still closes handle cleanly
            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_OPEN);
            send_afc(
                &mut server,
                n,
                AFC_OP_FILE_OPEN_RES,
                &9u64.to_le_bytes(),
                &[],
            );

            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_READ);
            send_afc(&mut server, n, AFC_OP_DATA, &[], &[0xAB; 32]);

            let (n, op, body) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_FILE_CLOSE);
            assert_eq!(u64::from_le_bytes(body[0..8].try_into().unwrap()), 9);
            send_afc(&mut server, n, AFC_OP_STATUS, &0u64.to_le_bytes(), &[]);
        });

        let mut afc = AfcClient::new(LockdownServiceStream::Plain(client));
        let entries = afc
            .read_dir("/PhotoData/Thumbnails/V2/DCIM/100APPLE/IMG_1.PNG")
            .unwrap()
            .unwrap();
        assert_eq!(entries, vec!["5005.JPG"]);

        let bytes = afc
            .read_file_bytes("/DCIM/100APPLE/IMG_1.PNG", 1024)
            .unwrap();
        assert_eq!(bytes.as_deref(), Some(b"hello world".as_slice()));

        let capped = afc.read_file_bytes("/DCIM/100APPLE/BIG.PNG", 16).unwrap();
        assert!(capped.is_none());
        assert!(afc.is_alive());

        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn afc_client_separates_header_and_data_and_poisons_on_packet_num_mismatch() {
        fn send_afc(
            stream: &mut UnixStream,
            num: u64,
            op: u64,
            header_payload: &[u8],
            data: &[u8],
        ) {
            let this_len = (AFC_HEADER_LEN + header_payload.len()) as u64;
            let entire_len = this_len + data.len() as u64;
            let mut buf = Vec::with_capacity(entire_len as usize);
            buf.extend_from_slice(AFC_MAGIC);
            buf.extend_from_slice(&entire_len.to_le_bytes());
            buf.extend_from_slice(&this_len.to_le_bytes());
            buf.extend_from_slice(&num.to_le_bytes());
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(header_payload);
            buf.extend_from_slice(data);
            stream.write_all(&buf).unwrap();
            stream.flush().unwrap();
        }
        fn recv_afc(stream: &mut UnixStream) -> u64 {
            let mut hdr = [0u8; AFC_HEADER_LEN];
            stream.read_exact(&mut hdr).unwrap();
            let entire_len = u64::from_le_bytes(hdr[8..16].try_into().unwrap()) as usize;
            let num = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
            let mut body = vec![0u8; entire_len - AFC_HEADER_LEN];
            stream.read_exact(&mut body).unwrap();
            num
        }

        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            // 1) AFC_OP_DATA with non-empty header_payload must NOT leak into data_payload.
            let n = recv_afc(&mut server);
            send_afc(&mut server, n, AFC_OP_DATA, b"hdr-meta", b"only.jpg\x00");

            // 2) Wrong packet_num must trigger afc_packet_num_mismatch and poison stream.
            let n = recv_afc(&mut server);
            send_afc(&mut server, n + 99, AFC_OP_DATA, &[], b"late.jpg\x00");
        });

        let mut afc = AfcClient::new(LockdownServiceStream::Plain(client));
        let entries = afc.read_dir("/DCIM").unwrap().unwrap();
        assert_eq!(entries, vec!["only.jpg"]);

        let err = afc.read_dir("/DCIM").unwrap_err();
        assert_eq!(err.message, "afc_packet_num_mismatch");
        assert!(!afc.is_alive());
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn afc_client_get_file_info_parses_regular_dir_birthtime_and_status_errors() {
        fn send_afc(
            stream: &mut UnixStream,
            num: u64,
            op: u64,
            header_payload: &[u8],
            data: &[u8],
        ) {
            let this_len = (AFC_HEADER_LEN + header_payload.len()) as u64;
            let entire_len = this_len + data.len() as u64;
            let mut buf = Vec::with_capacity(entire_len as usize);
            buf.extend_from_slice(AFC_MAGIC);
            buf.extend_from_slice(&entire_len.to_le_bytes());
            buf.extend_from_slice(&this_len.to_le_bytes());
            buf.extend_from_slice(&num.to_le_bytes());
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(header_payload);
            buf.extend_from_slice(data);
            stream.write_all(&buf).unwrap();
            stream.flush().unwrap();
        }
        fn recv_afc(stream: &mut UnixStream) -> (u64, u64, Vec<u8>) {
            let mut hdr = [0u8; AFC_HEADER_LEN];
            stream.read_exact(&mut hdr).unwrap();
            let entire_len = u64::from_le_bytes(hdr[8..16].try_into().unwrap()) as usize;
            let num = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
            let op = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
            let mut body = vec![0u8; entire_len - AFC_HEADER_LEN];
            stream.read_exact(&mut body).unwrap();
            (num, op, body)
        }

        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            // 1) Regular file with nanosecond st_mtime
            let (n, op, body) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_GET_FILE_INFO);
            assert_eq!(body, b"/DCIM/100APPLE/IMG_0001.HEIC\0");
            send_afc(
                &mut server,
                n,
                AFC_OP_DATA,
                &[],
                b"st_size\x004194304\0st_mtime\x001734000000000000000\0st_ifmt\0S_IFREG\0",
            );

            // 2) Protocol-level missing object (AFC_OP_STATUS = 8) must NOT poison stream
            let (n, op, _) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_GET_FILE_INFO);
            send_afc(&mut server, n, AFC_OP_STATUS, &8u64.to_le_bytes(), &[]);

            // 3) Directory with st_birthtime fallback (empty st_mtime skipped safely)
            let (n, op, body) = recv_afc(&mut server);
            assert_eq!(op, AFC_OP_GET_FILE_INFO);
            assert_eq!(body, b"/DCIM/100APPLE\0");
            send_afc(
                &mut server,
                n,
                AFC_OP_DATA,
                &[],
                b"st_size\x0068\0st_mtime\0\0st_birthtime\x001735000000000000000\0st_ifmt\0S_IFDIR\0",
            );
        });

        let mut afc = AfcClient::new(LockdownServiceStream::Plain(client));
        let reg = afc.get_file_info("/DCIM/100APPLE/IMG_0001.HEIC").unwrap();
        assert_eq!(
            reg,
            AfcFileInfo {
                size_bytes: 4_194_304,
                modified_at: 1_734_000_000,
                is_dir: false,
                is_reg: true,
            }
        );

        let missing = afc.get_file_info("/DCIM/100APPLE/MISSING.MOV").unwrap_err();
        assert_eq!(missing.message, "afc_info_status");
        assert_eq!(missing.detail.as_deref(), Some("8"));
        assert!(afc.is_alive(), "AFC_OP_STATUS must leave stream reusable");

        let dir = afc.get_file_info("/DCIM/100APPLE").unwrap();
        assert!(dir.is_dir);
        assert!(!dir.is_reg);
        assert_eq!(dir.modified_at, 1_735_000_000);
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn house_arrest_vend_documents_transitions_to_afc_and_surfaces_errors() {
        // 1) Successful VendDocuments transitions straight into an AFC stream
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let req = decode_lockdown_packet(&mut server).unwrap();
            let dict = req.as_dictionary().unwrap();
            assert_eq!(
                dict.get("Command").and_then(|v| v.as_string()),
                Some("VendDocuments")
            );
            assert_eq!(
                dict.get("Identifier").and_then(|v| v.as_string()),
                Some("com.firecore.infuse")
            );
            let mut resp = plist::Dictionary::new();
            resp.insert("Status".into(), plist::Value::String("Complete".into()));
            let frame = encode_lockdown_packet(&plist::Value::Dictionary(resp)).unwrap();
            server.write_all(&frame).unwrap();
            server.flush().unwrap();

            // Immediately receive AFC READ_DIR on the same socket
            let mut hdr = [0u8; AFC_HEADER_LEN];
            server.read_exact(&mut hdr).unwrap();
            assert_eq!(&hdr[0..8], AFC_MAGIC);
            let entire_len = u64::from_le_bytes(hdr[8..16].try_into().unwrap()) as usize;
            let num = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
            let op = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
            assert_eq!(op, AFC_OP_READ_DIR);
            let mut body = vec![0u8; entire_len - AFC_HEADER_LEN];
            server.read_exact(&mut body).unwrap();
            assert_eq!(body, b"/Documents\0");

            let data = b".\x00..\x00Movie.mkv\x00";
            let this_len = AFC_HEADER_LEN as u64;
            let reply_len = this_len + data.len() as u64;
            let mut reply = Vec::new();
            reply.extend_from_slice(AFC_MAGIC);
            reply.extend_from_slice(&reply_len.to_le_bytes());
            reply.extend_from_slice(&this_len.to_le_bytes());
            reply.extend_from_slice(&num.to_le_bytes());
            reply.extend_from_slice(&AFC_OP_DATA.to_le_bytes());
            reply.extend_from_slice(data);
            server.write_all(&reply).unwrap();
            server.flush().unwrap();
        });

        let mut afc = vend_house_arrest_documents(
            LockdownServiceStream::Plain(client),
            "com.firecore.infuse",
        )
        .unwrap();
        assert_eq!(
            afc.read_dir("/Documents").unwrap().unwrap(),
            vec!["Movie.mkv"]
        );
        handle.join().unwrap();

        // 2) Error response surfaces explicit house_arrest detail
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let _ = decode_lockdown_packet(&mut server).unwrap();
            let mut resp = plist::Dictionary::new();
            resp.insert(
                "Error".into(),
                plist::Value::String("ApplicationLookupFailed".into()),
            );
            let frame = encode_lockdown_packet(&plist::Value::Dictionary(resp)).unwrap();
            server.write_all(&frame).unwrap();
            server.flush().unwrap();
        });
        let err =
            vend_house_arrest_documents(LockdownServiceStream::Plain(client), "com.missing.app")
                .err()
                .expect("expected house_arrest error");
        assert_eq!(err.message, "house_arrest");
        assert_eq!(err.detail.as_deref(), Some("ApplicationLookupFailed"));
        handle.join().unwrap();
    }
}
