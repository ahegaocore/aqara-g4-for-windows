//! Local recording: H.264 (Annex-B from the AVIO splitter) + AAC
//! (ADTS) muxed into MP4 by a small self-contained writer — no
//! FFmpeg, no extra dependencies, exe stays small (M-046).
//!
//! Layout: ftyp + mdat (streamed, largesize patched at finalize) +
//! moov written at stop. One sample per chunk (stsc/stco tables are
//! bigger but trivially correct). Video timestamps are arrival-based
//! (timescale 1000, PTS = DTS, no ctts): the G4 sends a constant
//! ~20 fps stream, so this plays cleanly in Windows Media Player /
//! VLC. Recording waits for the first SPS+IDR before writing video
//! and drops audio until then, so files always start on a keyframe.
//! Pause/resume (auto-reconnect) freezes the timeline: the gap does
//! not become a frozen-frame hole in the file.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone)]
struct Sample {
    offset: u64,
    size: u32,
    ts_ms: i64,
    key: bool,
}

#[derive(Default)]
struct Track {
    samples: Vec<Sample>,
    // video
    width: u32,
    height: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    // audio
    sample_rate: u32,
    channels: u16,
    asc: [u8; 2],
}

impl Track {
    fn duration_ms(&self, default_ms: i64) -> i64 {
        match (self.samples.first(), self.samples.last()) {
            (Some(f), Some(l)) => (l.ts_ms - f.ts_ms + default_ms).max(default_ms),
            _ => 0,
        }
    }
    fn first_ts(&self) -> i64 {
        self.samples.first().map(|s| s.ts_ms).unwrap_or(0)
    }
}

pub struct Mp4Recorder {
    file: BufWriter<File>,
    pub path: PathBuf,
    started: Instant,
    paused_total_ms: i64,
    pause_start: Option<Instant>,
    pos: u64,
    mdat_size_pos: u64,
    video: Track,
    audio: Track,
    waiting_keyframe: bool,
    pub video_samples: u64,
    pub audio_samples: u64,
}

fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(payload);
    bx(kind, &body)
}

fn u32s(vals: &[u32]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Split Annex-B into NAL units (start codes stripped).
pub fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (nal_start, code_start)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push((i + 3, i));
            i += 3;
        } else if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i + 4, i));
            i += 4;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (idx, &(nal_start, _)) in starts.iter().enumerate() {
        let end = starts
            .get(idx + 1)
            .map(|&(_, code_start)| code_start)
            .unwrap_or(data.len());
        if nal_start < end {
            out.push(&data[nal_start..end]);
        }
    }
    out
}

const AAC_SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// Parse an ADTS frame: (raw AAC payload, sample_rate, channels, ASC).
pub fn parse_adts(adts: &[u8]) -> Option<(&[u8], u32, u16, [u8; 2])> {
    if adts.len() < 7 || adts[0] != 0xff || (adts[1] & 0xf0) != 0xf0 {
        return None;
    }
    let profile = ((adts[2] >> 6) & 0x3) + 1; // AudioObjectType
    let sr_idx = ((adts[2] >> 2) & 0xf) as usize;
    let channels = (((adts[2] & 0x1) << 2) | (adts[3] >> 6)) as u16;
    let sample_rate = *AAC_SAMPLE_RATES.get(sr_idx)?;
    if channels == 0 {
        return None;
    }
    let hdr = if adts[1] & 0x01 == 0 { 9 } else { 7 };
    if adts.len() <= hdr {
        return None;
    }
    let asc_bits = ((profile as u16) << 11) | ((sr_idx as u16) << 7) | ((channels as u16) << 3);
    Some((&adts[hdr..], sample_rate, channels, asc_bits.to_be_bytes()))
}

impl Mp4Recorder {
    pub fn new(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = BufWriter::new(File::create(path)?);
        let ftyp = bx(
            b"ftyp",
            b"isom\x00\x00\x02\x00isomiso2avc1mp41",
        );
        file.write_all(&ftyp)?;
        let mut pos = ftyp.len() as u64;
        // mdat with 64-bit largesize, patched in finalize().
        file.write_all(&1u32.to_be_bytes())?;
        file.write_all(b"mdat")?;
        let mdat_size_pos = pos + 8;
        file.write_all(&0u64.to_be_bytes())?;
        pos += 16;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            started: Instant::now(),
            paused_total_ms: 0,
            pause_start: None,
            pos,
            mdat_size_pos,
            video: Track::default(),
            audio: Track::default(),
            waiting_keyframe: true,
            video_samples: 0,
            audio_samples: 0,
        })
    }

    fn now_ms(&self) -> i64 {
        let elapsed = self.started.elapsed().as_millis() as i64 - self.paused_total_ms;
        match self.pause_start {
            Some(p) => elapsed - p.elapsed().as_millis() as i64,
            None => elapsed,
        }
    }

    pub fn elapsed_ms(&self) -> i64 {
        self.now_ms().max(0)
    }

    pub fn pause(&mut self) {
        if self.pause_start.is_none() {
            self.pause_start = Some(Instant::now());
            // Next video after reconnect must start on a keyframe,
            // otherwise the file has undecodable P-frames mid-stream.
            self.waiting_keyframe = true;
        }
    }

    pub fn resume(&mut self) {
        if let Some(p) = self.pause_start.take() {
            self.paused_total_ms += p.elapsed().as_millis() as i64;
        }
    }

    fn write_sample(&mut self, data: &[u8]) -> std::io::Result<u64> {
        let offset = self.pos;
        self.file.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(offset)
    }

    /// Feed one Annex-B access unit. Returns Ok(true) when written.
    pub fn write_video(&mut self, annex_b: &[u8], width: u32, height: u32) -> std::io::Result<bool> {
        if self.pause_start.is_some() {
            return Ok(false);
        }
        if width > 0 && height > 0 {
            self.video.width = width;
            self.video.height = height;
        }
        let nals = annex_b_nals(annex_b);
        let has_idr = nals.iter().any(|n| !n.is_empty() && (n[0] & 0x1f) == 5);
        for nal in &nals {
            if nal.is_empty() {
                continue;
            }
            match nal[0] & 0x1f {
                7 if self.video.sps.is_empty() => self.video.sps = nal.to_vec(),
                8 if self.video.pps.is_empty() => self.video.pps = nal.to_vec(),
                _ => {}
            }
        }
        if self.waiting_keyframe {
            if !has_idr || self.video.sps.is_empty() || self.video.pps.is_empty() {
                return Ok(false);
            }
            self.waiting_keyframe = false;
        }
        // AVCC sample: length-prefixed NALs, SPS/PPS/AUD excluded
        // (they live in avcC / are meaningless in MP4).
        let mut sample = Vec::with_capacity(annex_b.len());
        for nal in &nals {
            if nal.is_empty() || matches!(nal[0] & 0x1f, 7 | 8 | 9) {
                continue;
            }
            sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            sample.extend_from_slice(nal);
        }
        if sample.is_empty() {
            return Ok(false);
        }
        let ts_ms = self.now_ms();
        let size = sample.len() as u32;
        let offset = self.write_sample(&sample)?;
        self.video.samples.push(Sample { offset, size, ts_ms, key: has_idr });
        self.video_samples += 1;
        Ok(true)
    }

    /// Feed one ADTS AAC frame. Dropped until video has started so
    /// audio/video stay in sync from the first keyframe.
    pub fn write_audio(&mut self, adts: &[u8]) -> std::io::Result<bool> {
        if self.pause_start.is_some() || self.waiting_keyframe || self.video.samples.is_empty() {
            return Ok(false);
        }
        let Some((raw, sample_rate, channels, asc)) = parse_adts(adts) else {
            return Ok(false);
        };
        if self.audio.sample_rate == 0 {
            self.audio.sample_rate = sample_rate;
            self.audio.channels = channels;
            self.audio.asc = asc;
        }
        let ts_ms = self.now_ms();
        let size = raw.len() as u32;
        let raw = raw.to_vec();
        let offset = self.write_sample(&raw)?;
        self.audio.samples.push(Sample { offset, size, ts_ms, key: true });
        self.audio_samples += 1;
        Ok(true)
    }

    /// Finish the file. Err (and file removed) when no video landed.
    pub fn finalize(mut self) -> Result<PathBuf, String> {
        if self.video.samples.is_empty() {
            let path = self.path.clone();
            drop(self.file);
            let _ = std::fs::remove_file(&path);
            return Err("запись пуста: не было ключевого кадра".into());
        }
        self.file.flush().map_err(|e| e.to_string())?;
        let moov = self.build_moov();
        let mdat_size = self.pos - (self.mdat_size_pos - 8);
        let inner = self.file.get_mut();
        inner
            .seek(SeekFrom::Start(self.mdat_size_pos))
            .map_err(|e| e.to_string())?;
        inner.write_all(&mdat_size.to_be_bytes()).map_err(|e| e.to_string())?;
        inner.seek(SeekFrom::Start(self.pos)).map_err(|e| e.to_string())?;
        inner.write_all(&moov).map_err(|e| e.to_string())?;
        inner.flush().map_err(|e| e.to_string())?;
        Ok(self.path.clone())
    }

    fn build_moov(&self) -> Vec<u8> {
        let video_dur = self.video.duration_ms(50);
        let audio_dur = self.audio.duration_ms(64);
        let movie_dur = video_dur.max(audio_dur).max(1) as u32;
        let mut mvhd_payload = u32s(&[0, 0, 1000, movie_dur, 0x0001_0000]);
        mvhd_payload.extend_from_slice(&[0x01, 0x00, 0, 0]); // volume + reserved
        mvhd_payload.extend_from_slice(&[0u8; 8]);
        mvhd_payload.extend_from_slice(&u32s(&[
            0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000,
        ]));
        mvhd_payload.extend_from_slice(&[0u8; 24]);
        let next_id: u32 = if self.audio.samples.is_empty() { 2 } else { 3 };
        mvhd_payload.extend_from_slice(&next_id.to_be_bytes());
        let mvhd = full_box(b"mvhd", 0, 0, &mvhd_payload);

        let origin = self.video.first_ts().min(if self.audio.samples.is_empty() {
            i64::MAX
        } else {
            self.audio.first_ts()
        });
        let mut moov = mvhd;
        moov.extend_from_slice(&self.build_trak(1, &self.video, true, origin));
        if !self.audio.samples.is_empty() {
            moov.extend_from_slice(&self.build_trak(2, &self.audio, false, origin));
        }
        bx(b"moov", &moov)
    }

    fn build_trak(&self, track_id: u32, track: &Track, is_video: bool, origin: i64) -> Vec<u8> {
        let default_ms = if is_video { 50 } else { 64 };
        let dur_ms = track.duration_ms(default_ms);
        let delay_ms = (track.first_ts() - origin).max(0);

        let mut tkhd_payload = u32s(&[0, 0, track_id, 0, dur_ms as u32]);
        tkhd_payload.extend_from_slice(&[0u8; 8]);
        tkhd_payload.extend_from_slice(&[0, 0, 0, 0]); // layer, alternate group
        tkhd_payload.extend_from_slice(&if is_video { [0, 0] } else { [0x01, 0x00] }); // volume
        tkhd_payload.extend_from_slice(&[0, 0]);
        tkhd_payload.extend_from_slice(&u32s(&[
            0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000,
        ]));
        let (w, h) = if is_video {
            (
                if track.width > 0 { track.width } else { 1920 },
                if track.height > 0 { track.height } else { 1080 },
            )
        } else {
            (0, 0)
        };
        tkhd_payload.extend_from_slice(&u32s(&[w << 16, h << 16]));
        let tkhd = full_box(b"tkhd", 0, 0x7, &tkhd_payload);

        // Edit list only when this track starts after the other one.
        let edts = if delay_ms > 0 {
            let mut elst_payload = u32s(&[2, delay_ms as u32]);
            elst_payload.extend_from_slice(&(-1i32).to_be_bytes());
            elst_payload.extend_from_slice(&[0, 1, 0, 0]); // rate 1.0
            elst_payload.extend_from_slice(&u32s(&[dur_ms as u32, 0]));
            elst_payload.extend_from_slice(&[0, 1, 0, 0]);
            bx(b"edts", &full_box(b"elst", 0, 0, &elst_payload))
        } else {
            Vec::new()
        };

        let timescale: u32 = if is_video { 1000 } else { track.sample_rate.max(8000) };
        let mdhd_dur = if is_video {
            dur_ms as u32
        } else {
            (dur_ms as i64 * timescale as i64 / 1000) as u32
        };
        let mut mdhd_payload = u32s(&[0, 0, timescale, mdhd_dur]);
        mdhd_payload.extend_from_slice(&[0x55, 0xc4, 0, 0]); // 'und' + pre_defined
        let mdhd = full_box(b"mdhd", 0, 0, &mdhd_payload);

        let (handler, name): (&[u8; 4], &[u8]) = if is_video {
            (b"vide", b"VideoHandler\0")
        } else {
            (b"soun", b"SoundHandler\0")
        };
        let mut hdlr_payload = u32s(&[0]);
        hdlr_payload.extend_from_slice(handler);
        hdlr_payload.extend_from_slice(&[0u8; 12]);
        hdlr_payload.extend_from_slice(name);
        let hdlr = full_box(b"hdlr", 0, 0, &hdlr_payload);

        let media_header = if is_video {
            full_box(b"vmhd", 0, 1, &[0u8; 8])
        } else {
            full_box(b"smhd", 0, 0, &[0u8; 4])
        };
        let dinf = bx(
            b"dinf",
            &bx(b"dref", &{
                // dref is a full box: version/flags, entry count, url.
                let mut body = vec![0u8, 0, 0, 0];
                body.extend_from_slice(&u32s(&[1]));
                body.extend_from_slice(&full_box(b"url ", 0, 1, &[]));
                body
            }),
        );

        // stsd
        let entry = if is_video {
            self.avc1_entry(track, w, h)
        } else {
            self.mp4a_entry(track, dur_ms)
        };
        let mut stsd_payload = u32s(&[1]);
        stsd_payload.extend_from_slice(&entry);
        let stsd = full_box(b"stsd", 0, 0, &stsd_payload);

        // stts: run-length durations from arrival timestamps.
        let durations: Vec<u32> = track
            .samples
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let delta_ms = track
                    .samples
                    .get(i + 1)
                    .map(|n| (n.ts_ms - s.ts_ms).clamp(5, 2000))
                    .unwrap_or(default_ms);
                if is_video {
                    delta_ms as u32
                } else {
                    ((delta_ms * timescale as i64 / 1000).clamp(256, 8192)) as u32
                }
            })
            .collect();
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for d in durations {
            match runs.last_mut() {
                Some((count, dur)) if *dur == d => *count += 1,
                _ => runs.push((1, d)),
            }
        }
        let mut stts_payload = u32s(&[runs.len() as u32]);
        for (count, dur) in runs {
            stts_payload.extend_from_slice(&u32s(&[count, dur]));
        }
        let stts = full_box(b"stts", 0, 0, &stts_payload);

        let stss = if is_video {
            let keys: Vec<u32> = track
                .samples
                .iter()
                .enumerate()
                .filter(|(_, s)| s.key)
                .map(|(i, _)| i as u32 + 1)
                .collect();
            let mut p = u32s(&[keys.len() as u32]);
            p.extend_from_slice(&u32s(&keys));
            full_box(b"stss", 0, 0, &p)
        } else {
            Vec::new()
        };

        // One sample per chunk.
        let stsc = full_box(b"stsc", 0, 0, &u32s(&[1, 1, 1, 1]));
        let mut stsz_payload = u32s(&[0, track.samples.len() as u32]);
        stsz_payload.extend_from_slice(&u32s(
            &track.samples.iter().map(|s| s.size).collect::<Vec<_>>(),
        ));
        let stsz = full_box(b"stsz", 0, 0, &stsz_payload);
        let mut co64_payload = u32s(&[track.samples.len() as u32]);
        for s in &track.samples {
            co64_payload.extend_from_slice(&s.offset.to_be_bytes());
        }
        let co64 = full_box(b"co64", 0, 0, &co64_payload);

        let mut stbl = stsd;
        stbl.extend_from_slice(&stts);
        stbl.extend_from_slice(&stss);
        stbl.extend_from_slice(&stsc);
        stbl.extend_from_slice(&stsz);
        stbl.extend_from_slice(&co64);

        let mut minf = media_header;
        minf.extend_from_slice(&dinf);
        minf.extend_from_slice(&bx(b"stbl", &stbl));

        let mut mdia = mdhd;
        mdia.extend_from_slice(&hdlr);
        mdia.extend_from_slice(&bx(b"minf", &minf));

        let mut trak = tkhd;
        trak.extend_from_slice(&edts);
        trak.extend_from_slice(&bx(b"mdia", &mdia));
        bx(b"trak", &trak)
    }

    fn avc1_entry(&self, track: &Track, width: u32, height: u32) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&[0u8; 6]);
        p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
        p.extend_from_slice(&[0u8; 16]); // pre_defined/reserved
        p.extend_from_slice(&(width as u16).to_be_bytes());
        p.extend_from_slice(&(height as u16).to_be_bytes());
        p.extend_from_slice(&u32s(&[0x0048_0000, 0x0048_0000, 0])); // 72 dpi, reserved
        p.extend_from_slice(&1u16.to_be_bytes()); // frame_count
        p.extend_from_slice(&[0u8; 32]); // compressorname
        p.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
        p.extend_from_slice(&(-1i16).to_be_bytes());
        // avcC
        let mut avcc = vec![1u8];
        if track.sps.len() >= 4 {
            avcc.extend_from_slice(&track.sps[1..4]);
        } else {
            avcc.extend_from_slice(&[0x64, 0, 0x28]);
        }
        avcc.push(0xff); // 4-byte lengths
        avcc.push(0xe1); // 1 SPS
        avcc.extend_from_slice(&(track.sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&track.sps);
        avcc.push(1); // 1 PPS
        avcc.extend_from_slice(&(track.pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&track.pps);
        p.extend_from_slice(&bx(b"avcC", &avcc));
        bx(b"avc1", &p)
    }

    fn mp4a_entry(&self, track: &Track, dur_ms: i64) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&[0u8; 6]);
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&[0u8; 8]); // reserved
        p.extend_from_slice(&track.channels.to_be_bytes());
        p.extend_from_slice(&16u16.to_be_bytes()); // sample size
        p.extend_from_slice(&[0u8; 4]); // pre_defined + reserved
        p.extend_from_slice(&((track.sample_rate << 16) as u32).to_be_bytes());
        // esds
        let total_bytes: u64 = track.samples.iter().map(|s| s.size as u64).sum();
        let bitrate = if dur_ms > 0 {
            (total_bytes * 8 * 1000 / dur_ms as u64) as u32
        } else {
            32000
        };
        let mut dec_specific = vec![0x05u8, 2];
        dec_specific.extend_from_slice(&track.asc);
        let mut dec_config = vec![0x04u8, 13 + dec_specific.len() as u8, 0x40, 0x15];
        dec_config.extend_from_slice(&[0u8; 3]); // bufferSizeDB
        dec_config.extend_from_slice(&bitrate.to_be_bytes());
        dec_config.extend_from_slice(&bitrate.to_be_bytes());
        dec_config.extend_from_slice(&dec_specific);
        let sl = [0x06u8, 1, 0x02];
        let mut es = vec![0x03u8, (3 + dec_config.len() + sl.len()) as u8, 0, 2, 0];
        es.extend_from_slice(&dec_config);
        es.extend_from_slice(&sl);
        p.extend_from_slice(&full_box(b"esds", 0, 0, &es));
        bx(b"mp4a", &p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access_units(data: &[u8]) -> Vec<Vec<u8>> {
        // Reuse the decode test approach: SPS/PPS merged into IDR AU.
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 4 <= data.len() {
            if data[i..i + 4] == [0, 0, 0, 1] {
                starts.push(i);
                i += 4;
            } else {
                i += 1;
            }
        }
        let mut bounds = vec![0usize];
        for &st in &starts[1..] {
            if matches!(data[st + 4] & 31, 7 | 1 | 5) {
                bounds.push(st);
            }
        }
        bounds.push(data.len());
        let mut out = Vec::new();
        let mut pending: Option<usize> = None;
        for w in bounds.windows(2) {
            let has_slice = starts
                .iter()
                .any(|&st| st >= w[0] && st < w[1] && matches!(data[st + 4] & 31, 1 | 5));
            if !has_slice {
                if pending.is_none() {
                    pending = Some(w[0]);
                }
                continue;
            }
            out.push(data[pending.take().unwrap_or(w[0])..w[1]].to_vec());
        }
        out
    }

    fn adts_frame(payload_len: usize) -> Vec<u8> {
        // AAC LC, 16 kHz (sr_idx 8), mono, no CRC — as the G4 sends.
        let frame_len = 7 + payload_len;
        let mut f = vec![
            0xff,
            0xf1,
            (1 << 6) | (8 << 2) | 0,       // profile-1=1, sr_idx=8, ch high bit 0
            (1 << 6) | ((frame_len >> 11) as u8 & 0x3), // ch=1, frame len high
            ((frame_len >> 3) & 0xff) as u8,
            (((frame_len & 0x7) << 5) | 0x1f) as u8,
            0xfc,
        ];
        f.extend(std::iter::repeat(0x11).take(payload_len));
        f
    }

    #[test]
    fn adts_parse_g4_shape() {
        let f = adts_frame(100);
        let (raw, sr, ch, asc) = parse_adts(&f).expect("parse");
        assert_eq!(raw.len(), 100);
        assert_eq!(sr, 16000);
        assert_eq!(ch, 1);
        // AAC LC (2), sr_idx 8, mono: 00010 1000 0001 000
        assert_eq!(asc, [0x14, 0x08]);
    }

    #[test]
    fn mp4_recording_finalizes_with_both_tracks() {
        let dir = std::env::temp_dir().join("aqara-m046-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rec.mp4");
        let data = include_bytes!("../tests/data/bframes_160x90.h264");
        let aus = access_units(data);
        let mut rec = Mp4Recorder::new(&path).unwrap();
        let mut written = 0;
        for (i, au) in aus.iter().enumerate() {
            if rec.write_video(au, 160, 90).unwrap() {
                written += 1;
            }
            if i % 2 == 0 {
                rec.write_audio(&adts_frame(80)).unwrap();
            }
        }
        assert!(written >= 35, "video samples written: {written}");
        assert!(rec.audio_samples > 0);
        let out = rec.finalize().expect("finalize");
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        for needle in [&b"mdat"[..], b"moov", b"avc1", b"avcC", b"mp4a", b"esds", b"stss", b"co64"] {
            assert!(
                bytes.windows(4).any(|w| w == needle),
                "missing box {}",
                String::from_utf8_lossy(needle)
            );
        }
        // mdat largesize must cover exactly up to moov.
        let moov_pos = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let mdat_pos = bytes.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        let largesize = u64::from_be_bytes(bytes[mdat_pos + 8..mdat_pos + 16].try_into().unwrap());
        assert_eq!(mdat_pos as u64 + largesize, moov_pos as u64);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn empty_recording_is_removed() {
        let dir = std::env::temp_dir().join("aqara-m046-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("empty.mp4");
        let mut rec = Mp4Recorder::new(&path).unwrap();
        // P-frame only (no SPS/IDR): nothing written.
        rec.write_video(&[0, 0, 0, 1, 0x41, 0x9a], 640, 360).unwrap();
        assert!(rec.finalize().is_err());
        assert!(!path.exists());
    }
}
