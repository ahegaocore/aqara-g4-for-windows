// Offline decoder check: decode_check <file.h264> <file.aac>
use aqara_g4::media::{AudioDecoder, OpenH264VideoDecoder, SymphoniaAacDecoder, VideoDecoder};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let h264 = std::fs::read(&args[1]).unwrap();
    let mut v = OpenH264VideoDecoder::new();
    let frames = v.decode(&h264);
    println!("video frames: {} size: {:?}", frames.len(), frames.first().map(|f| (f.width, f.height)));
    let aac = std::fs::read(&args[2]).unwrap();
    let mut a = SymphoniaAacDecoder::new();
    let mut pcm = Vec::new();
    let mut pos = 0;
    while pos + 7 <= aac.len() {
        let len = (((aac[pos + 3] & 0x03) as usize) << 11)
            | ((aac[pos + 4] as usize) << 3)
            | ((aac[pos + 5] >> 5) as usize);
        if len == 0 || pos + len > aac.len() { break; }
        pcm.extend(a.decode(&aac[pos..pos + len]));
        pos += len;
    }
    let peak = pcm.iter().fold(0f32, |m, s| m.max(s.abs()));
    println!("audio pcm samples: {} peak: {peak:.3}", pcm.len());
}
