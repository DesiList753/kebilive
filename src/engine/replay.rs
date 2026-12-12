//! Repetición instantánea: los últimos segundos de lo que se emite o se
//! graba, guardados en memoria tal como salen del codificador. Guardarlos en
//! un archivo no vuelve a codificar nada ni cuesta tarjeta gráfica.

use super::flv::{MediaPacket, PacketKind, StreamInfo};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Tope de memoria: con una grabación de mucha calidad, cinco minutos serían
/// más de un gigabyte. Al llegar aquí se recuerda menos tiempo.
const MAX_BYTES: usize = 768 * 1024 * 1024;
/// Sin paquetes durante este tiempo, quien llenaba la memoria ha terminado y
/// otro codificador puede quedársela.
const STALE: Duration = Duration::from_millis(1500);

/// La memoria de la repetición. La llena un codificador cada vez (ver `Feed`).
#[derive(Default)]
pub struct Replay {
    /// Segundos que se recuerdan; 0: apagada.
    seconds: AtomicU32,
    feeds: AtomicU64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Quién la llena y cuándo mandó su último paquete.
    source: Option<(u64, Instant)>,
    info: Option<StreamInfo>,
    /// La cabecera de vídeo vigente al principio de `packets`.
    video_header: Option<MediaPacket>,
    packets: VecDeque<MediaPacket>,
    bytes: usize,
}

fn is_keyframe(pkt: &MediaPacket) -> bool {
    pkt.kind == PacketKind::Video && pkt.keyframe && !pkt.header
}

impl State {
    fn clear(&mut self) {
        *self = Self::default();
    }

    /// Momento del último fotograma y del primer keyframe.
    fn span(&self) -> Option<(u32, u32)> {
        let first = self.packets.iter().find(|pkt| is_keyframe(pkt))?.ts_ms;
        let last = self.packets.iter().rev().find(|pkt| pkt.kind == PacketKind::Video && !pkt.header)?.ts_ms;
        Some((first, last))
    }

    /// Suelta lo más antiguo mientras lo que queda, empezando en un keyframe,
    /// siga cubriendo `seconds` (o mientras se pase del tope de memoria).
    fn trim(&mut self, seconds: u32) {
        loop {
            let Some((_, last)) = self.span() else { return };
            let mut keyframes = self.packets.iter().enumerate().filter(|(_, pkt)| is_keyframe(pkt));
            let (Some(_), Some((cut, second))) = (keyframes.next(), keyframes.next()) else { return };
            let enough = last.wrapping_sub(second.ts_ms) >= seconds.saturating_mul(1000);
            if !enough && self.bytes <= MAX_BYTES {
                return;
            }
            for pkt in self.packets.drain(..cut) {
                self.bytes -= pkt.data.len();
                if pkt.kind == PacketKind::Video && pkt.header {
                    self.video_header = Some(pkt);
                }
            }
        }
    }
}

impl Replay {
    /// Segundos que se recuerdan a partir de ahora. `None` la apaga y suelta
    /// lo que tenía.
    pub fn set_seconds(&self, seconds: Option<u32>) {
        self.seconds.store(seconds.unwrap_or(0), Ordering::Relaxed);
        if seconds.is_none() {
            self.state.lock().clear();
        }
    }

    /// Por donde un codificador (el del directo o el de la grabación) manda
    /// sus paquetes.
    pub fn feed(self: &Arc<Self>, info: StreamInfo) -> Feed {
        Feed { replay: self.clone(), id: self.feeds.fetch_add(1, Ordering::Relaxed) + 1, info }
    }

    /// Segundos que hay guardados ahora mismo.
    #[cfg(test)]
    pub fn held_secs(&self) -> u32 {
        self.state.lock().span().map_or(0, |(first, last)| last.wrapping_sub(first) / 1000)
    }

    /// Lo guardado, listo para escribirlo en un archivo: empieza por la
    /// cabecera de vídeo y sigue desde un keyframe. `None` si no hay nada.
    pub fn snapshot(&self) -> Option<(StreamInfo, Vec<MediaPacket>)> {
        let state = self.state.lock();
        let info = state.info.clone()?;
        state.span()?;
        let mut packets = Vec::with_capacity(state.packets.len() + 1);
        packets.extend(state.video_header.clone());
        packets.extend(state.packets.iter().cloned());
        Some((info, packets))
    }
}

/// La entrada de un codificador a la memoria de la repetición. Si hay dos a
/// la vez (se emite y se graba con su propio codificador), la llena el que
/// empezó antes; el otro la hereda cuando ese termina.
pub struct Feed {
    replay: Arc<Replay>,
    id: u64,
    info: StreamInfo,
}

impl Feed {
    /// `video_header`: la cabecera de vídeo vigente en este codificador, por
    /// si empieza a llenar la memoria a mitad de camino.
    pub fn push(&self, pkt: &MediaPacket, video_header: impl FnOnce() -> Option<MediaPacket>) {
        let seconds = self.replay.seconds.load(Ordering::Relaxed);
        if seconds == 0 || pkt.track != 0 || pkt.kind == PacketKind::Script || (pkt.kind == PacketKind::Audio && pkt.header) {
            return;
        }
        let now = Instant::now();
        let mut state = self.replay.state.lock();
        match state.source {
            Some((id, _)) if id == self.id => {}
            Some((_, last)) if now.saturating_duration_since(last) < STALE => return,
            _ => {
                // Los paquetes de dos codificadores no se pueden mezclar.
                state.clear();
                state.info = Some(self.info.clone());
                state.video_header = video_header();
            }
        }
        state.source = Some((self.id, now));
        state.bytes += pkt.data.len();
        state.packets.push_back(pkt.clone());
        // Sólo cambia lo que sobra cuando llega un keyframe nuevo.
        if is_keyframe(pkt) {
            state.trim(seconds);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::flv;

    fn info() -> StreamInfo {
        StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false }
    }

    /// Un segundo de vídeo y audio que empieza en `second`, con un keyframe al principio.
    fn push_second(feed: &Feed, second: u32) {
        for frame in 0..30 {
            let ts = second * 1000 + frame * 33;
            feed.push(&flv::video_frame(&[1, 2, 3], frame == 0, ts, 0, false), || None);
            feed.push(&flv::audio_frame(&[4, 5], ts), || None);
        }
    }

    #[test]
    fn keeps_the_last_seconds_from_a_keyframe() {
        let replay = Arc::new(Replay::default());
        let feed = replay.feed(info());
        // Apagada no guarda nada.
        push_second(&feed, 0);
        assert!(replay.snapshot().is_none());
        assert_eq!(replay.held_secs(), 0);

        replay.set_seconds(Some(5));
        let header = flv::video_sequence_header_track(&[9, 9], false, 0);
        feed.push(&header, || None);
        feed.push(&flv::audio_sequence_header(), || None);
        for second in 0..20 {
            push_second(&feed, second);
        }
        let (_, packets) = replay.snapshot().expect("hay repetición");
        // Empieza por la cabecera de vídeo (aunque su paquete ya se soltó) y un keyframe.
        assert!(packets[0].header && packets[0].kind == PacketKind::Video);
        assert!(is_keyframe(&packets[1]), "{:?}", packets[1]);
        // Cubre los cinco segundos pedidos y no mucho más que un keyframe de margen.
        let first = packets[1].ts_ms;
        let last = packets.iter().rev().find(|pkt| pkt.kind == PacketKind::Video).unwrap().ts_ms;
        assert!((5000..7000).contains(&(last - first)), "{first}..{last}");
        assert_eq!(replay.held_secs(), (last - first) / 1000);
        assert!(packets.iter().all(|pkt| pkt.kind != PacketKind::Audio || !pkt.header));

        // Al apagarla suelta lo guardado.
        replay.set_seconds(None);
        assert!(replay.snapshot().is_none());
    }

    #[test]
    fn one_encoder_fills_it_at_a_time() {
        let replay = Arc::new(Replay::default());
        replay.set_seconds(Some(5));
        let (stream, record) = (replay.feed(info()), replay.feed(StreamInfo { hevc: true, ..info() }));
        push_second(&stream, 0);
        // El segundo codificador no se mezcla mientras el primero sigue vivo.
        push_second(&record, 100);
        let (info, packets) = replay.snapshot().unwrap();
        assert!(!info.hevc);
        assert!(packets.iter().all(|pkt| pkt.ts_ms < 100_000));
        // Cuando el primero calla, el otro se queda con la memoria desde cero,
        // con su cabecera de vídeo.
        replay.state.lock().source.as_mut().unwrap().1 -= STALE * 2;
        let header = flv::video_sequence_header_track(&[7], true, 0);
        record.push(&flv::video_frame(&[1], true, 200_000, 0, true), || Some(header.clone()));
        let (info, packets) = replay.snapshot().unwrap();
        assert!(info.hevc);
        assert_eq!(packets.len(), 2);
        assert!(packets[0].header && packets[1].ts_ms == 200_000);
        // Y ahora el que no entra es el primero.
        push_second(&stream, 1);
        assert_eq!(replay.snapshot().unwrap().1.len(), 2);
    }

    #[test]
    fn other_tracks_and_metadata_stay_out() {
        let replay = Arc::new(Replay::default());
        replay.set_seconds(Some(5));
        let feed = replay.feed(info());
        feed.push(&flv::metadata_packet(&info()), || None);
        let other_track = flv::video_frame_track(1, true, 0, 0, false, 1, |dst| {
            dst.push(1);
            true
        });
        feed.push(&other_track.unwrap(), || None);
        assert!(replay.snapshot().is_none());
    }
}
