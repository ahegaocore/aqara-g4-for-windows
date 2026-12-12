// Offline recording check: record_check <in.h264> <in.aac> <out.mp4>
// Feeds Annex-B access units + ADTS frames into Mp4Recorder.
use aqara_g4::recording::Mp4Recorder;

fn access_units(data: &[u8]) -> Vec<&[u8]> {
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
        out.push(&data[pending.take().unwrap_or(w[0])..w[1]]);
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let h264 = std::fs::read(&args[1]).unwrap();
    let aac = std::fs::read(&args[2]).unwrap();
    let mut rec = Mp4Recorder::new(std::path::Path::new(&args[3])).unwrap();
    let mut apos = 0usize;
    for au in access_units(&h264) {
        rec.write_video(au, 160, 90).unwrap();
        for _ in 0..2 {
            if apos + 7 <= aac.len() {
                let len = (((aac[apos + 3] & 0x03) as usize) << 11)
                    | ((aac[apos + 4] as usize) << 3)
                    | ((aac[apos + 5] >> 5) as usize);
                if len == 0 || apos + len > aac.len() {
                    break;
                }
                rec.write_audio(&aac[apos..apos + len]).unwrap();
                apos += len;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    println!("written: {}", rec.finalize().unwrap().display());
}
