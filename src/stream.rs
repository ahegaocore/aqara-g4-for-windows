//! Session stream thread: cloud login -> bootstrap -> PPPP connect ->
//! AUTH 4096 -> STREAM_START 4124 (ch3) -> SESSION_START 4098 (ch0) ->
//! receive loop (reorder/splitter per DRW channel, H.264 + AAC decode,
//! SET_QUALITY probing, KEYFRAME retries). Port of app.py Worker._stream
//! and _receive_loop, validated live on G4 in the Python prototype.

use crate::aqara::bootstrap;
use crate::aqara::cloud::CloudClient;
use crate::aqara::commands::*;
use crate::aqara::ioctl;
use crate::aqara::session::{Incoming, Session};
use crate::media::avio::{AvioSplitter, ReorderBuffer};
use crate::media::{AudioDecoder, AudioSink, OpenH264VideoDecoder, SharedLatestFrame, SymphoniaAacDecoder, VideoDecoder};
use crate::recording::Mp4Recorder;
use serde_json::json;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const MEDIA_CHANNELS: [u8; 3] = [1, 4, 5];
const AUDIO_CHANNEL: u8 = 2;

#[derive(Clone)]
pub struct Device {
    pub did: String,
    pub name: String,
    pub model: String,
    /// Raw cloud record (panel base fields: room, firmware, ...).
    pub raw: serde_json::Value,
}

pub fn login_and_devices(region: &str, email: &str, password: &str) -> Result<Vec<Device>, String> {
    let client = CloudClient::new(region).map_err(|e| e.to_string())?;
    let tokens = client.login(email, password).map_err(|e| e.to_string())?;
    let devices = client.device_list(&tokens.token).map_err(|e| e.to_string())?;
    Ok(devices
        .iter()
        .filter_map(|d| {
            let did = d["did"].as_str()?.to_string();
            Some(Device {
                did,
                name: d["deviceName"].as_str().unwrap_or("Камера").to_string(),
                model: d["model"].as_str().unwrap_or_default().to_string(),
                raw: d.clone(),
            })
        })
        .collect())
}

pub enum StreamEvent {
    Status(String),
    // No Frame variant on purpose (M-055): decoded 1080p RGBA is
    // ~8.3 MB at ~20 fps, and this channel is unbounded. While
    // the main window was tray-hidden its polling did not run,
    // so frames queued here at ~166 MB/s — the 19 GB leak.
    // Frames go only through SharedLatestFrame (one retained
    // frame, overwritten), which both windows read directly.
    Stats(String),
    Started,
    Stopped,
    Error(String),
    /// Recording toggled: (active, path or error text).
    Recording(bool, String),
}

pub enum StreamCommand {
    SetQuality(Quality),
    ToggleRecording,
    Stop,
}

pub struct StreamConfig {
    pub region: String,
    pub email: String,
    pub password: String,
    pub did: String,
    pub hub_ip: String,
    pub quality: Quality,
    /// Direct latest-frame publication for the deferred PiP
    /// viewport, independent of the (possibly tray-hidden) main
    /// window's event polling (M-055).
    pub latest_frame: SharedLatestFrame,
}

pub struct StreamHandle {
    pub events: Receiver<StreamEvent>,
    commands: Sender<StreamCommand>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl StreamHandle {
    pub fn set_quality(&self, q: Quality) {
        let _ = self.commands.send(StreamCommand::SetQuality(q));
    }
    pub fn toggle_recording(&self) {
        let _ = self.commands.send(StreamCommand::ToggleRecording);
    }
    pub fn stop(mut self) {
        let _ = self.commands.send(StreamCommand::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Auto-reconnect supervisor (M-046): network drop, hub reboot and
/// Windows sleep/wake all surface as a failed/stalled attempt; the
/// supervisor retries with backoff 2/5/10/20/30 s (cap), redoing
/// mDNS + cloud login + bootstrap + PPPP from scratch each time, so
/// a changed hub IP or expired sign heals itself. Only a wrong
/// password (cloud code 810) is fatal — retrying cannot fix it.
/// Recording survives reconnects: the MP4 timeline pauses during
/// the outage and resumes on the next keyframe.
pub fn spawn(cfg: StreamConfig, audio: AudioSink) -> StreamHandle {
    let (ev_tx, ev_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let join = std::thread::spawn(move || {
        let mut quality = cfg.quality;
        let mut recorder: Option<Mp4Recorder> = None;
        let mut pending_record = false;
        let mut attempt: u32 = 0;
        'outer: loop {
            if pending_record && recorder.is_none() {
                pending_record = false;
                recorder = start_recording(&ev_tx);
            }
            let outcome = run(&cfg, &audio, &ev_tx, &cmd_rx, &mut quality, &mut recorder);
            match outcome {
                Ok(()) => break, // Stop command
                Err(e) if e.contains("810") => {
                    let _ = ev_tx.send(StreamEvent::Error(e));
                    break;
                }
                Err(e) => {
                    attempt += 1;
                    if let Some(rec) = recorder.as_mut() {
                        rec.pause();
                    }
                    let backoff = [2u64, 5, 10, 20, 30][(attempt as usize - 1).min(4)];
                    let _ = ev_tx.send(StreamEvent::Status(format!(
                        "Соединение потеряно ({e}). Переподключение через {backoff} с…"
                    )));
                    // Interruptible backoff: Stop/quality/record
                    // commands stay responsive while waiting.
                    let deadline = Instant::now() + Duration::from_secs(backoff);
                    loop {
                        let Some(remain) = deadline.checked_duration_since(Instant::now())
                        else {
                            break;
                        };
                        match cmd_rx.recv_timeout(remain.min(Duration::from_millis(250))) {
                            Ok(StreamCommand::Stop) => break 'outer,
                            Ok(StreamCommand::SetQuality(q)) => quality = q,
                            Ok(StreamCommand::ToggleRecording) => {
                                if recorder.is_some() {
                                    stop_recording(&mut recorder, &ev_tx);
                                } else {
                                    pending_record = !pending_record;
                                    let _ = ev_tx.send(StreamEvent::Status(
                                        if pending_record {
                                            "Запись начнётся после переподключения".into()
                                        } else {
                                            "Запись отменена".into()
                                        },
                                    ));
                                }
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        }
        if recorder.is_some() {
            stop_recording(&mut recorder, &ev_tx);
        }
        let _ = ev_tx.send(StreamEvent::Stopped);
    });
    StreamHandle { events: ev_rx, commands: cmd_tx, join: Some(join) }
}

fn start_recording(ev: &Sender<StreamEvent>) -> Option<Mp4Recorder> {
    let path = crate::platform::recordings_dir()
        .join(format!("AqaraG4_{}.mp4", crate::platform::timestamp_for_filename()));
    match Mp4Recorder::new(&path) {
        Ok(rec) => {
            let _ = ev.send(StreamEvent::Recording(true, path.display().to_string()));
            let _ = ev.send(StreamEvent::Status(format!(
                "Запись: {}",
                path.display()
            )));
            Some(rec)
        }
        Err(e) => {
            let _ = ev.send(StreamEvent::Recording(
                false,
                format!("Не удалось начать запись: {e}"),
            ));
            None
        }
    }
}

fn stop_recording(recorder: &mut Option<Mp4Recorder>, ev: &Sender<StreamEvent>) {
    if let Some(rec) = recorder.take() {
        match rec.finalize() {
            Ok(path) => {
                let _ = ev.send(StreamEvent::Recording(false, path.display().to_string()));
                let _ = ev.send(StreamEvent::Status(format!(
                    "Запись сохранена: {}",
                    path.display()
                )));
            }
            Err(e) => {
                let _ = ev.send(StreamEvent::Recording(false, e.clone()));
                let _ = ev.send(StreamEvent::Status(format!("Запись: {e}")));
            }
        }
    }
}

fn quality_channels(q: Quality) -> &'static [u32] {
    match q {
        Quality::P1080 | Quality::Auto => &[0],
        Quality::P720 => &[1],
    }
}

fn run(
    cfg: &StreamConfig,
    audio: &AudioSink,
    ev: &Sender<StreamEvent>,
    cmd: &Receiver<StreamCommand>,
    quality: &mut Quality,
    recorder: &mut Option<Mp4Recorder>,
) -> Result<(), String> {
    let status = |s: &str| {
        let _ = ev.send(StreamEvent::Status(s.to_string()));
    };
    // Hub IP: manual setting wins; empty = auto via mDNS discovery
    // (Doorbell Repeater announcement), manual stays the fallback.
    // mDNS runs in parallel with the cloud login + bootstrap below
    // (M-053): sequentially they stacked up to several seconds on
    // every start, which is exactly the autostart path.
    let mdns_rx = if cfg.hub_ip.trim().is_empty() {
        status("Поиск хаба в сети (mDNS)…");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::platform::discover_hub_ip_mdns(Duration::from_secs(3)));
        });
        Some(rx)
    } else {
        None
    };
    status("Вход в облако Aqara…");
    let client = CloudClient::new(&cfg.region).map_err(|e| e.to_string())?;
    let tokens = client.login(&cfg.email, &cfg.password).map_err(|e| e.to_string())?;
    status("P2P bootstrap…");
    let creds = bootstrap::bootstrap(&client, &tokens.token, &cfg.did).map_err(|e| e.to_string())?;
    let hub_ip = match mdns_rx {
        Some(rx) => match rx.recv().ok().flatten() {
            Some(ip) => {
                status(&format!("IP хаба найден через mDNS: {ip}"));
                ip
            }
            None => {
                return Err(
                    "IP хаба не найден автоматически: укажите его вручную в панели «Информация»"
                        .into(),
                )
            }
        },
        None => cfg.hub_ip.trim().to_string(),
    };

    status("PPPP-сессия с хабом…");
    let mut sess = Session::new(creds.cipher_key.clone(), creds.did_blob, hub_ip)
        .map_err(|e| e.to_string())?;
    sess.connect(Duration::from_secs(10)).map_err(|e| e.to_string())?;

    // AUTH body exactly as validated in app.py (no device_id field).
    sess.send_ioctl(
        AUTH_REQ,
        Some(&json!({
            "timestamp": creds.time,
            "app_sign": creds.sign,
            "app_public_key": creds.app_pub_hex,
        })),
        0,
    )
    .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut auth_ok = false;
    while Instant::now() < deadline {
        if let Some(Incoming::Drw { payload, .. }) = sess.recv() {
            if payload.starts_with(b"lumi") {
                if let Ok((iotype, _, body)) = ioctl::parse(&payload) {
                    if iotype == AUTH_RESP {
                        if body["code"].as_i64() == Some(0) {
                            auth_ok = true;
                        }
                        break;
                    }
                }
            }
        }
    }
    if !auth_ok {
        return Err("AUTH отклонён хабом".into());
    }
    if let Some(rec) = recorder.as_mut() {
        rec.resume();
    }
    status("AUTH принят. Запуск видео…");
    sess.send_ioctl(STREAM_START_REQ, None, 3).map_err(|e| e.to_string())?;
    sess.send_ioctl(SESSION_START_REQ, None, 0).map_err(|e| e.to_string())?;
    let _ = ev.send(StreamEvent::Started);

    let result = receive_loop(&mut sess, creds.video_key, quality, audio, ev, cmd, recorder, &cfg.latest_frame);
    let _ = sess.send_ioctl(SESSION_STOP_REQ, None, 0);
    sess.close();
    status("Просмотр остановлен");
    result
}

#[allow(clippy::too_many_arguments)]
fn receive_loop(
    sess: &mut Session,
    video_key: [u8; 32],
    quality: &mut Quality,
    audio: &AudioSink,
    ev: &Sender<StreamEvent>,
    cmd: &Receiver<StreamCommand>,
    recorder: &mut Option<Mp4Recorder>,
    latest_frame: &SharedLatestFrame,
) -> Result<(), String> {
    let mut video_dec = OpenH264VideoDecoder::new();
    let mut audio_dec = SymphoniaAacDecoder::new();
    let mut reorders: HashMap<u8, ReorderBuffer> = HashMap::new();
    let mut splitters: HashMap<u8, AvioSplitter> = HashMap::new();
    let mut decoder_started = false;
    let mut session_started = false;
    let started = Instant::now();
    let mut next_retry = started + Duration::from_secs(2);
    let mut next_keyframe = started + Duration::from_millis(1500);
    let mut next_stats = started + Duration::from_secs(1);
    let (mut frames, mut frame_w, mut frame_h) = (0u64, 0u32, 0u32);
    let (mut stats_frames, mut stats_bytes, mut datagrams) = (0u64, 0u64, 0u64);
    // SET_QUALITY probing state, as in app.py.
    let mut probing = false;
    let mut probe_idx = 0usize;
    let mut probe_deadline = started;
    let mut quality_applied: Option<Quality> = None;
    let incoming_rx = sess.spawn_receiver();
    let mut next_gap_keyframe = started;
    // M-046 stall/suspend detection -> Err -> supervisor reconnects.
    let mut last_datagram = Instant::now();
    let mut prev_loop = Instant::now();
    let mut quality_channel_sent: Option<u32> = None;

    loop {
        while let Ok(c) = cmd.try_recv() {
            match c {
                StreamCommand::Stop => return Ok(()),
                StreamCommand::SetQuality(q) => {
                    *quality = q;
                    quality_applied = None;
                    probing = false;
                }
                StreamCommand::ToggleRecording => {
                    if recorder.is_some() {
                        stop_recording(recorder, ev);
                    } else {
                        *recorder = start_recording(ev);
                    }
                }
            }
        }
        let now = Instant::now();
        // A >5 s jump between 100 ms loop iterations means the PC
        // slept (or the process was frozen): the PPPP session and
        // cloud sign are stale, reconnect from scratch.
        if now.duration_since(prev_loop) > Duration::from_secs(5) {
            return Err("система просыпалась, сессия устарела".into());
        }
        prev_loop = now;
        if frames == 0 && now.duration_since(started) > Duration::from_secs(25) {
            return Err("видео не пошло за 25 с".into());
        }
        if frames > 0 && now.duration_since(last_datagram) > Duration::from_secs(10) {
            return Err("нет датаграмм от хаба 10 с".into());
        }
        if !session_started && now >= next_retry {
            let _ = sess.send_ioctl(SESSION_START_REQ, None, 0);
            next_retry = now + Duration::from_secs(2);
        }
        if session_started && frames == 0 && now >= next_keyframe {
            let _ = sess.send_ioctl(KEYFRAME_REQ, None, 0);
            next_keyframe = now + Duration::from_millis(1500);
        }
        if session_started && frames > 0 {
            let target_h = if *quality == Quality::P720 { 720 } else { 1080 };
            let reached = if *quality == Quality::P720 {
                frame_h > 360 && frame_h <= 720
            } else {
                frame_h >= target_h
            };
            if quality_applied != Some(*quality) && !probing {
                probing = true;
                probe_idx = 0;
                probe_deadline = now;
                quality_applied = Some(*quality);
            }
            if probing {
                if reached {
                    probing = false;
                    let _ = ev.send(StreamEvent::Status(format!(
                        "Качество: канал {}, {}x{}",
                        quality_channel_sent.map(|c| c.to_string()).unwrap_or_else(|| "—".into()),
                        frame_w, frame_h
                    )));
                } else if now >= probe_deadline {
                    let channels = quality_channels(*quality);
                    if probe_idx < channels.len() {
                        let ch = channels[probe_idx];
                        probe_idx += 1;
                        quality_channel_sent = Some(ch);
                        let _ = sess.send_ioctl(SET_QUALITY_REQ, Some(&json!({"channel": ch})), 0);
                        let _ = sess.send_ioctl(KEYFRAME_REQ, None, 0);
                        decoder_started = false;
                        video_dec.reset();
                        for sp in splitters.values_mut() {
                            sp.reset();
                        }
                        probe_deadline = now + Duration::from_secs(6);
                        let _ = ev.send(StreamEvent::Status(format!(
                            "Качество: пробую SET_QUALITY канал {ch} (сейчас {frame_w}x{frame_h})"
                        )));
                    } else {
                        probing = false;
                        let _ = ev.send(StreamEvent::Status(format!(
                            "Качество: каналы не подняли разрешение, остаётся {frame_w}x{frame_h}"
                        )));
                    }
                }
            }
        }
        if now >= next_stats {
            let (mut sp_video, mut sp_audio, mut sp_resync) = (0u64, 0u64, 0u64);
            for sp in splitters.values() {
                sp_video += sp.video_frames;
                sp_audio += sp.audio_frames;
                sp_resync += sp.resyncs;
            }
            let (mut dup, mut gaps) = (0u64, 0u64);
            for r in reorders.values() {
                dup += r.duplicates;
                gaps += r.gaps;
            }
            let _ = ev.send(StreamEvent::Stats(format!(
                "Разрешение: {}x{} | Кадров: {} | {} fps | {} kbit/s | датаграмм: {} | \
                 видео-кадров (splitter): {} | аудио-кадров: {} (декодировано {}) | \
                 ошибок декодера: видео {}, аудио {} | ресинков: {} | дублей: {} | пропусков seq: {}",
                frame_w, frame_h, frames, stats_frames, stats_bytes * 8 / 1000, datagrams,
                sp_video, sp_audio, audio_dec.decoded,
                video_dec.errors, audio_dec.errors, sp_resync, dup, gaps
            )));
            stats_frames = 0;
            stats_bytes = 0;
            next_stats = now + Duration::from_secs(1);
        }
        for (ch, reorder) in reorders.iter_mut() {
            let stale = reorder.flush_stale();
            if !stale.is_empty() {
                if let Some(sp) = splitters.get_mut(ch) {
                    sp.reset();
                }
                if *ch != AUDIO_CHANNEL {
                    decoder_started = false;
                    // Lost datagram: ask the camera for a keyframe at
                    // once instead of waiting out the GOP (M-044).
                    if now >= next_gap_keyframe {
                        let _ = sess.send_ioctl(KEYFRAME_REQ, None, 0);
                        next_gap_keyframe = now + Duration::from_millis(1500);
                    }
                }
                feed(
                    *ch, video_key, &stale, &mut splitters, &mut video_dec, &mut audio_dec, audio,
                    &mut decoder_started, &mut frames, &mut stats_frames, &mut stats_bytes,
                    &mut frame_w, &mut frame_h, recorder, latest_frame,
                );
            }
        }

        let Ok(incoming) = incoming_rx.recv_timeout(Duration::from_millis(100)) else { continue };
        datagrams += 1;
        last_datagram = Instant::now();
        let Incoming::Drw { channel, seq, payload } = incoming else { continue };
        if payload.starts_with(b"lumi") {
            if let Ok((iotype, _, body)) = ioctl::parse(&payload) {
                match iotype {
                    SESSION_START_RESP if !session_started => {
                        session_started = true;
                        let _ = ev.send(StreamEvent::Status("Видео идёт".into()));
                    }
                    SET_QUALITY_RESP => {
                        let _ = ev.send(StreamEvent::Status(format!(
                            "SET_QUALITY ответ 4111: {body} (канал {}, сейчас {frame_w}x{frame_h})",
                            quality_channel_sent.map(|c| c.to_string()).unwrap_or_else(|| "—".into())
                        )));
                    }
                    _ => {}
                }
            }
            continue;
        }
        if MEDIA_CHANNELS.contains(&channel) || channel == AUDIO_CHANNEL {
            let payloads = reorders.entry(channel).or_default().push(seq, payload);
            if !payloads.is_empty() {
                feed(
                    channel, video_key, &payloads, &mut splitters, &mut video_dec, &mut audio_dec, audio,
                    &mut decoder_started, &mut frames, &mut stats_frames, &mut stats_bytes,
                    &mut frame_w, &mut frame_h, recorder, latest_frame,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn feed(
    channel: u8,
    video_key: [u8; 32],
    payloads: &[Vec<u8>],
    splitters: &mut HashMap<u8, AvioSplitter>,
    video_dec: &mut OpenH264VideoDecoder,
    audio_dec: &mut SymphoniaAacDecoder,
    audio: &AudioSink,
    decoder_started: &mut bool,
    frames: &mut u64,
    stats_frames: &mut u64,
    stats_bytes: &mut u64,
    frame_w: &mut u32,
    frame_h: &mut u32,
    recorder: &mut Option<Mp4Recorder>,
    latest_frame: &SharedLatestFrame,
) {
    for p in payloads {
        *stats_bytes += p.len() as u64;
    }
    let splitter = splitters.entry(channel).or_insert_with(|| AvioSplitter::new(video_key));
    let (video_tails, audio_frames) = splitter.feed(payloads);
    for adts in &audio_frames {
        if let Some(rec) = recorder.as_mut() {
            let _ = rec.write_audio(adts);
        }
        let pcm = audio_dec.decode(adts);
        audio.push_pcm_16k(&pcm);
    }
    for data in &video_tails {
        if let Some(rec) = recorder.as_mut() {
            // Raw Annex-B AU into the MP4 (recorder itself waits for
            // SPS+IDR); dimensions from the last decoded frame.
            let _ = rec.write_video(data, *frame_w, *frame_h);
        }
        if !*decoder_started {
            // Start only on SPS keyframe; P-frames before it are green.
            let has_sps = data.windows(5).any(|w| {
                w[..4] == [0, 0, 0, 1] && (w[4] & 0x1f) == 7
            }) || data.windows(4).any(|w| w[..3] == [0, 0, 1] && (w[3] & 0x1f) == 7);
            if !has_sps {
                continue;
            }
            *decoder_started = true;
        }
        for frame in video_dec.decode(data) {
            *frame_w = frame.width;
            *frame_h = frame.height;
            *frames += 1;
            *stats_frames += 1;
            // Publish the single retained latest frame; both the
            // main window and deferred PiP read it directly. Never
            // queue frames in the unbounded event channel (M-055).
            latest_frame.lock().unwrap().publish(frame);
        }
    }
}
