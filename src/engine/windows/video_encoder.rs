//! Codificador de vídeo en Windows: Media Foundation (NVENC, AMF, Quick Sync o
//! el codificador por software de Windows), ver `platform::mf`.
//!
//! El codificador entrega Annex B; aquí se separan los conjuntos de parámetros
//! (SPS/PPS/VPS) para la cabecera de secuencia y el resto se empaqueta con
//! prefijos de longitud, que es lo que llevan RTMP y MP4.

use crate::config::{EncoderKind, H264Profile, RateControl};
use crate::engine::flv;
use crate::engine::sys::PixelBuffer;
use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use platform::d3d::{Device, Texture};
use platform::mf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub use crate::engine::encoding::{FrameTick, KeyframeClock, KeyframeNeed, KeyframeRequester, PacketSink, VideoEncoderConfig};

/// `kind`, o H.264 si pide HEVC y no hay codificador HEVC (GPU antigua, máquina
/// virtual o equipo sin GPU): mejor eso que no poder emitir ni grabar.
pub fn usable_kind(kind: EncoderKind) -> EncoderKind {
    if kind.is_hevc() && !mf::has_encoder(mf::Codec::Hevc) {
        log::warn!("No hay codificador HEVC en este equipo: se usa H.264");
        return EncoderKind::H264Hardware;
    }
    kind
}

struct Output {
    sink: PacketSink,
    hevc: bool,
    track: u8,
    last_config: Mutex<Vec<u8>>,
    encoded: AtomicU64,
    failed: AtomicU64,
}

pub struct VideoEncoder {
    cfg: VideoEncoderConfig,
    encoder: mf::VideoEncoder,
    device: Arc<Device>,
    keyframes: Arc<KeyframeClock>,
    output: Arc<Output>,
    bitrate_kbps: AtomicU32,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    /// Codificador cuyos paquetes van a la pista `track` de una conexión
    /// multipista. Acepta frames de cualquier tamaño: se escalan al suyo.
    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    /// Como [`Self::new_track`], con los keyframes de `keyframes` (compartido por
    /// las calidades de una misma conexión).
    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        _input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        let device = Device::shared()
            .ok_or_else(|| anyhow!("{}", crate::i18n::tr("No hay GPU con Direct3D 11", "No Direct3D 11 GPU available")))?;
        let hevc = cfg.kind.is_hevc();
        let kbps = cfg.bitrate_kbps.max(100);
        let fps = cfg.fps.max(1);
        let settings = mf::EncoderConfig {
            width: cfg.width,
            height: cfg.height,
            fps,
            bitrate_bps: kbps.saturating_mul(1000),
            codec: if hevc { mf::Codec::Hevc } else { mf::Codec::H264 },
            profile: match cfg.profile {
                H264Profile::Baseline => mf::Profile::Baseline,
                H264Profile::Main => mf::Profile::Main,
                H264Profile::High => mf::Profile::High,
            },
            cbr: cfg.rate_control == RateControl::Cbr,
            low_latency: cfg.real_time,
            quality: cfg.quality.map(|q| (q.clamp(0.0, 1.0) * 100.0).round() as u32),
            gop_frames: fps * cfg.keyframe_sec.clamp(1, 10),
            hardware: cfg.kind != EncoderKind::H264Software,
            vendor: None,
        };
        let output = Arc::new(Output {
            sink,
            hevc,
            track,
            last_config: Mutex::new(Vec::new()),
            encoded: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        });
        let out = output.clone();
        let encoder = mf::VideoEncoder::new(&device, &settings, Box::new(move |packet| on_packet(&out, &packet)))
            .map_err(|e| anyhow!("{}: {e}", crate::i18n::tr("No se pudo abrir el codificador de vídeo", "Could not open the video encoder")))?;
        log::info!(
            "Codificador de vídeo: {} · {}×{} a {fps} fps · {kbps} kbps{}",
            encoder.name(),
            cfg.width,
            cfg.height,
            if encoder.hardware() { " (GPU)" } else { " (software)" },
        );
        Ok(Self { cfg: cfg.clone(), encoder, device, keyframes, output, bitrate_kbps: AtomicU32::new(kbps) })
    }

    /// ¿Codifica el chip de la GPU?
    pub fn hardware(&self) -> Option<bool> {
        Some(self.encoder.hardware())
    }

    /// Bitrate de vídeo actual (kbps).
    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    /// Con qué se abrió, con el bitrate de ahora: para abrir otro igual.
    pub fn config(&self) -> VideoEncoderConfig {
        VideoEncoderConfig { bitrate_kbps: self.bitrate_kbps(), ..self.cfg.clone() }
    }

    /// Cambia el bitrate sin reiniciar el codificador (bitrate dinámico).
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let kbps = kbps.clamp(100, 500_000);
        self.encoder.set_bitrate(kbps.saturating_mul(1000));
        self.bitrate_kbps.store(kbps, Ordering::Relaxed);
        true
    }

    /// Pide un keyframe (a todo su grupo, si comparte reloj).
    pub fn request(&self, need: KeyframeNeed) {
        self.keyframes.request(need);
    }

    /// Codifica un frame con su tiempo de medios como reloj del GOP (sin lienzo).
    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        let keyframe = self.keyframes.decide(tick, self.cfg.keyframe_sec);
        let accepted = self.texture_of(frame).is_some_and(|texture| self.encoder.encode(texture, pts_ms, duration_ms, keyframe));
        if !accepted {
            // El keyframe que tocaba no se pierde: va en el siguiente frame.
            if keyframe {
                self.keyframes.request(KeyframeNeed::Now);
            }
            self.output.failed.fetch_add(1, Ordering::Relaxed);
        }
        accepted
    }

    /// La textura de un frame: la suya si vive en la GPU; si no, se sube.
    fn texture_of(&self, frame: &PixelBuffer) -> Option<Arc<Texture>> {
        if let Some(texture) = frame.texture() {
            return Some(texture.clone());
        }
        if frame.format() != platform::frame::PixelFormat::Bgra {
            return None;
        }
        let plane = frame.plane(0)?;
        Texture::from_bgra(&self.device, plane.width as u32, plane.height as u32, plane.data, plane.stride).map(Arc::new)
    }

    pub fn frames_encoded(&self) -> u64 {
        self.output.encoded.load(Ordering::Relaxed)
    }

    pub fn frames_failed(&self) -> u64 {
        self.output.failed.load(Ordering::Relaxed)
    }
}

/// Cada frame codificado: cabecera de secuencia si cambió y el frame en sí.
fn on_packet(out: &Output, packet: &mf::Packet<'_>) {
    let ts_ms = packet.dts_ms.max(0) as u32;
    let mut sets = ParameterSets::default();
    let mut frame: Vec<&[u8]> = Vec::new();
    let mut keyframe = packet.keyframe;
    for nal in nal_units(packet.data) {
        match classify(nal, out.hevc) {
            Nal::Parameters => sets.add(nal, out.hevc),
            Nal::Delimiter => {}
            Nal::Keyframe => {
                keyframe = true;
                frame.push(nal);
            }
            Nal::Other => frame.push(nal),
        }
    }
    if keyframe && !sets.complete(out.hevc) {
        // Hay codificadores que sólo los dan en el tipo de medios.
        for nal in nal_units(packet.parameter_sets) {
            if classify(nal, out.hevc) == Nal::Parameters {
                sets.add(nal, out.hevc);
            }
        }
    }
    if let Some(config) = sets.config(out.hevc) {
        let mut last = out.last_config.lock();
        if *last != config {
            let mut header = flv::video_sequence_header_track(&config, out.hevc, out.track);
            header.ts_ms = ts_ms;
            (out.sink)(header);
            *last = config;
        }
    }
    let len: usize = frame.iter().map(|nal| nal.len() + 4).sum();
    if len == 0 {
        return;
    }
    let cts = (packet.pts_ms - packet.dts_ms).clamp(0, 10_000) as i32;
    let packet = flv::video_frame_track(len, keyframe, ts_ms, cts, out.hevc, out.track, |body| {
        for nal in &frame {
            body.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            body.extend_from_slice(nal);
        }
        true
    });
    if let Some(packet) = packet {
        out.encoded.fetch_add(1, Ordering::Relaxed);
        (out.sink)(packet);
    }
}

/// Unidades NAL de un flujo Annex B (sin sus códigos de inicio).
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    // Una NAL nunca acaba en cero: los que queden al final son del siguiente código.
    fn trimmed(nal: &[u8]) -> &[u8] {
        let end = nal.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
        &nal[..end]
    }
    let mut units = Vec::new();
    let mut start = None;
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at..at + 3] == [0, 0, 1] {
            if let Some(start) = start {
                units.push(trimmed(&data[start..at]));
            }
            start = Some(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    if let Some(start) = start {
        units.push(trimmed(&data[start..]));
    }
    units.retain(|nal| !nal.is_empty());
    units
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Nal {
    /// SPS, PPS o VPS.
    Parameters,
    /// Delimitador de unidad de acceso: no viaja en FLV ni MP4.
    Delimiter,
    /// Trozo de un frame por el que se puede empezar a decodificar.
    Keyframe,
    Other,
}

fn hevc_type(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3F
}

fn classify(nal: &[u8], hevc: bool) -> Nal {
    if hevc {
        match hevc_type(nal) {
            32..=34 => Nal::Parameters,
            35 => Nal::Delimiter,
            16..=21 => Nal::Keyframe,
            _ => Nal::Other,
        }
    } else {
        match nal[0] & 0x1F {
            7 | 8 => Nal::Parameters,
            9 => Nal::Delimiter,
            5 => Nal::Keyframe,
            _ => Nal::Other,
        }
    }
}

/// Los conjuntos de parámetros de un frame (el primero de cada tipo).
#[derive(Default)]
struct ParameterSets<'a> {
    vps: Option<&'a [u8]>,
    sps: Option<&'a [u8]>,
    pps: Option<&'a [u8]>,
}

impl<'a> ParameterSets<'a> {
    fn add(&mut self, nal: &'a [u8], hevc: bool) {
        let slot = match (hevc, if hevc { hevc_type(nal) } else { nal[0] & 0x1F }) {
            (true, 32) => &mut self.vps,
            (true, 33) | (false, 7) => &mut self.sps,
            _ => &mut self.pps,
        };
        slot.get_or_insert(nal);
    }

    fn complete(&self, hevc: bool) -> bool {
        self.sps.is_some() && self.pps.is_some() && (!hevc || self.vps.is_some())
    }

    /// El registro de configuración del decodificador (avcC o hvcC).
    fn config(&self, hevc: bool) -> Option<Vec<u8>> {
        let (sps, pps) = (self.sps?, self.pps?);
        if hevc { hvcc(self.vps?, sps, pps) } else { avcc(sps, pps) }
    }
}

/// `nal` con su longitud de 16 bits delante.
fn push_sized(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
    out.extend_from_slice(nal);
}

/// AVCDecoderConfigurationRecord.
fn avcc(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 || sps.len() > 0xFFFF || pps.len() > 0xFFFF {
        return None;
    }
    let mut out = Vec::with_capacity(sps.len() + pps.len() + 16);
    // Versión, perfil, compatibilidad y nivel; longitudes de 4 bytes; un SPS.
    out.extend_from_slice(&[1, sps[1], sps[2], sps[3], 0xFF, 0xE1]);
    push_sized(&mut out, sps);
    out.push(1);
    push_sized(&mut out, pps);
    if matches!(sps[1], 100 | 110 | 122 | 144) {
        // Los perfiles High declaran además croma 4:2:0 y 8 bits.
        out.extend_from_slice(&[0xFC | 1, 0xF8, 0xF8, 0]);
    }
    Some(out)
}

/// HEVCDecoderConfigurationRecord (4:2:0 de 8 bits, que es lo que se codifica).
fn hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if [vps, sps, pps].iter().any(|nal| nal.len() > 0xFFFF) {
        return None;
    }
    // El perfil, el nivel y sus restricciones están al principio del SPS, tras
    // quitar los bytes de prevención de emulación (00 00 03 → 00 00).
    let mut rbsp = Vec::with_capacity(24);
    let mut zeros = 0;
    for &byte in sps.iter().take(32) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        rbsp.push(byte);
    }
    // Cabecera de la NAL (2), ids y capas (1) y `profile_tier_level` (12).
    let profile = rbsp.get(3..15)?;
    let nested = rbsp[2] & 1;
    let mut out = Vec::with_capacity(vps.len() + sps.len() + pps.len() + 40);
    out.push(1);
    out.extend_from_slice(profile);
    out.extend_from_slice(&[0xF0, 0x00, 0xFC, 0xFC | 1, 0xF8, 0xF8, 0, 0]);
    // Una capa temporal y longitudes de 4 bytes.
    out.push(1 << 3 | nested << 2 | 3);
    out.push(3);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind);
        out.extend_from_slice(&[0, 1]);
        push_sized(&mut out, nal);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::flv::MediaPacket;
    use crate::engine::sys::test_frame;
    use std::time::Duration;

    #[test]
    fn splits_annex_b_and_builds_avcc() {
        let sps = [0x67, 100, 0, 31, 0xAC];
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let idr = [0x65, 0x88, 0x84];
        let mut stream = vec![0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1];
        stream.extend_from_slice(&sps);
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend_from_slice(&pps);
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&idr);
        let units = nal_units(&stream);
        assert_eq!(units, vec![&[0x09, 0xF0][..], &sps[..], &pps[..], &idr[..]]);
        let kinds: Vec<Nal> = units.iter().map(|nal| classify(nal, false)).collect();
        assert_eq!(kinds, [Nal::Delimiter, Nal::Parameters, Nal::Parameters, Nal::Keyframe]);

        let config = avcc(&sps, &pps).unwrap();
        assert_eq!(&config[..8], &[1, 100, 0, 31, 0xFF, 0xE1, 0, 5]);
        assert_eq!(&config[8..13], &sps);
        assert_eq!(&config[13..16], &[1, 0, 4]);
        assert_eq!(&config[config.len() - 4..], &[0xFD, 0xF8, 0xF8, 0]);
    }

    fn encode_some(kind: EncoderKind) -> Option<Vec<MediaPacket>> {
        let cfg = VideoEncoderConfig {
            width: 640, height: 360, fps: 30, bitrate_kbps: 1500, keyframe_sec: 1,
            kind, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let packets = Arc::new(Mutex::new(Vec::new()));
        let seen = packets.clone();
        let encoder = match VideoEncoder::new(&cfg, Box::new(move |packet| seen.lock().push(packet))) {
            Ok(encoder) => encoder,
            Err(e) => {
                eprintln!("sin codificador {kind:?}: {e}");
                return None;
            }
        };
        let software = encoder.hardware() == Some(false);
        if software && kind != EncoderKind::H264Software {
            // Sin GPU (como en el CI) se abre el de software, que ya se prueba como tal.
            eprintln!("sin codificador {kind:?} en la GPU");
            return None;
        }
        // Por software, a tiempo real: más deprisa, con las demás pruebas en marcha, se llena la cola.
        let pace = Duration::from_millis(if software { 33 } else { 10 });
        let frame = test_frame::bgra(640, 360);
        for i in 0..75u64 {
            // Sin reintentos: un frame rechazado pasaría su keyframe al siguiente.
            // Redondeo hacia arriba: cada frame cae en su propio tick del reloj de keyframes.
            assert!(encoder.encode(&frame, (i * 1000).div_ceil(30), 33), "{kind:?}: frame {i} rechazado");
            std::thread::sleep(pace);
        }
        for _ in 0..300 {
            if encoder.frames_encoded() >= 70 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(encoder);
        let packets = std::mem::take(&mut *packets.lock());
        Some(packets)
    }

    #[test]
    fn encoders_emit_a_header_and_periodic_keyframes() {
        let mut ran = 0;
        for kind in EncoderKind::ALL {
            let Some(packets) = encode_some(kind) else { continue };
            ran += 1;
            assert!(packets[0].header, "{kind:?}: primero la cabecera de secuencia");
            assert!(packets[1].keyframe && !packets[1].header, "{kind:?}: después, un keyframe");
            let frames: Vec<&MediaPacket> = packets.iter().filter(|p| !p.header).collect();
            assert!(frames.len() >= 70, "{kind:?}: {} frames", frames.len());
            // Un keyframe por segundo: en 75 frames a 30 fps, tres.
            let keyframes = frames.iter().filter(|p| p.keyframe).count();
            assert_eq!(keyframes, 3, "{kind:?}");
            assert!(frames.windows(2).all(|w| w[0].ts_ms <= w[1].ts_ms), "{kind:?}: tiempos en orden");
        }
        assert!(ran > 0, "al menos el codificador por software existe");
    }
}
