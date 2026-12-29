//! Плейлисты HLS: теми же строками, что у TorrServer.

use crate::conf::Conf;
use crate::line::Line;
use crate::mp4::Init;
use crate::probe::Track;
use crate::run::{Plan, channels, converts};
use std::fmt::Write;

/// Субтитры в списке: номер, имя, язык.
pub struct Sub<'a> {
    pub index: usize,
    pub name: &'a str,
    pub language: &'a str,
}

pub fn sub_name(t: &Track) -> String {
    if t.title.is_empty() { format!("Subtitle {}", t.index) } else { t.title.clone() }
}

fn quoted(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Дробь без лишних нулей.
fn short(v: f64, digits: usize) -> String {
    format!("{v:.digits$}").trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Наибольшая и средняя скорость, бит в секунду; средняя 0 — неизвестна.
fn speed(p: &Plan) -> (u64, u64) {
    let c: &Conf = &p.conf;
    let many = p.audio.as_ref().is_some_and(|t| channels(c, t) > 2);
    let ours = c.video_bitrate as u64 * 1000 + c.aac_bitrate as u64 * if many { 2000 } else { 1000 };
    if converts(c, &p.probe) {
        return (ours * 125 / 100, ours);
    }
    if p.probe.file_size > 0 && p.probe.duration > 0 {
        let average = (p.probe.file_size as f64 * 8.0 / (p.probe.duration as f64 / 1e9)).ceil() as u64;
        return (average.saturating_mul(3) / 2, average);
    }
    ((ours * 3 / 2).max(4_000_000), 0)
}

pub fn master(id: &str, p: &Plan, init: &Init, subs: &[Sub], audio: i64, seconds: i64) -> String {
    let mut o = String::from("#EXTM3U\n#EXT-X-VERSION:7\n\n");
    for s in subs {
        let (name, language) = (quoted(s.name), quoted(if s.language.is_empty() { "und" } else { s.language }));
        let _ = write!(o, "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{name}\",LANGUAGE=\"{language}\"");
        let _ = writeln!(o, ",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,URI=\"/gst/{id}/subs/{}.m3u8\"", s.index);
    }
    if !subs.is_empty() {
        o.push('\n');
    }
    let (most, average) = speed(p);
    let _ = write!(o, "#EXT-X-STREAM-INF:BANDWIDTH={most}");
    if average > 0 {
        let _ = write!(o, ",AVERAGE-BANDWIDTH={average}");
    }
    if let Some(v) = p.probe.video() {
        let (w, h) = if init.width > 0 && init.height > 0 { (init.width, init.height) } else { (v.width, v.height) };
        if w > 0 && h > 0 {
            let _ = write!(o, ",RESOLUTION={w}x{h}");
        }
        if v.frame_rate_num > 0 && v.frame_rate_den > 0 {
            let _ = write!(o, ",FRAME-RATE={}", short(f64::from(v.frame_rate_num) / f64::from(v.frame_rate_den), 3));
        }
        if !init.codecs.is_empty() {
            let _ = write!(o, ",CODECS=\"{}\"", init.codecs);
        }
        let dynamic = v.is_hdr() && !p.conf.hdr;
        let range = match (init.range, v.video_transfer) {
            _ if converts(&p.conf, &p.probe) && !dynamic => "SDR",
            ("", "pq") => "PQ",
            ("", "hlg") => "HLG",
            (r, _) => r,
        };
        if !range.is_empty() {
            let _ = write!(o, ",VIDEO-RANGE={range}");
        }
    }
    if !subs.is_empty() {
        o += ",SUBTITLES=\"subs\"";
    }
    let _ = write!(o, "\n/gst/{id}/video.m3u8?audio={audio}");
    if seconds > 0 {
        let _ = write!(o, "&seconds={seconds}");
    }
    o + "\n"
}

/// `map` — строка о заголовке, `item` — адрес куска.
fn list(line: &Line, start: usize, map: &str, item: impl Fn(usize) -> String) -> String {
    let count = line.count();
    let start = start.min(count);
    let mut o = String::from("#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:7\n");
    let _ = writeln!(o, "#EXT-X-TARGETDURATION:{}", line.longest().div_ceil(1_000_000_000).max(1));
    let _ = write!(o, "#EXT-X-MEDIA-SEQUENCE:{start}\n{map}");
    for i in start..count {
        let _ = writeln!(o, "#EXTINF:{},\n{}", short((line.end(i) - line.start(i)) as f64 / 1e9, 6), item(i));
    }
    o + "#EXT-X-ENDLIST\n"
}

pub fn video(line: &Line, start: usize, audio: i64) -> String {
    let start = start.min(line.count());
    let from = if start > 0 { format!("&seconds={}", line.start(start) / 1_000_000_000) } else { String::new() };
    list(line, start, &format!("#EXT-X-MAP:URI=\"init.mp4?audio={audio}{from}\"\n"), |i| format!("seg/{i}.m4s"))
}

/// Лишний перевод строки в конце — тоже как у TorrServer.
pub fn subtitles(line: &Line, track: usize) -> String {
    list(line, 0, "", |i| format!("{track}/{i}.vtt")) + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Probe;
    use std::sync::Arc;
    use ts_contract::Hash;

    const S: u64 = 1_000_000_000;

    fn plan(conf: Conf, probe: &str, line: Line) -> Plan {
        let mut probe = Probe::read(probe.as_bytes(), 2_656_763).unwrap();
        probe.duration = line.duration();
        let texts = probe.tracks.iter().filter(|t| t.is_text()).map(|t| (t.clone(), Arc::default())).collect();
        Plan { key: (Hash([1; 20]), 1), len: 1, conf, audio: probe.audio(0).cloned(), voice: None, probe, line, texts }
    }

    #[test]
    fn like_torrserver() {
        let one = r#"{"streams":[{"index":0,"codec_name":"h264","codec_type":"video","width":640,"height":360,"avg_frame_rate":"25/1"},
            {"index":1,"codec_name":"mp2","codec_type":"audio","channels":1}],"format":{"format_name":"matroska","duration":"24"}}"#;
        let init = Init { bytes: vec![], codecs: "avc1.64001E,mp4a.40.2".into(), width: 640, height: 360, ..Init::default() };
        let line = Line::by_cues((0..12).map(|i| i * 2 * S).collect(), 24 * S).unwrap();
        let p = plan(Conf::default(), one, line);
        let subs = [Sub { index: 0, name: "а\"\n", language: "ru" }, Sub { index: 1000, name: "film.rus.srt", language: "" }];
        let m = "#EXTM3U\n#EXT-X-VERSION:7\n\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"а\\\" \",LANGUAGE=\"ru\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,URI=\"/gst/H.z/subs/0.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"film.rus.srt\",LANGUAGE=\"und\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,URI=\"/gst/H.z/subs/1000.m3u8\"\n\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1328382,AVERAGE-BANDWIDTH=885588,RESOLUTION=640x360,FRAME-RATE=25,CODECS=\"avc1.64001E,mp4a.40.2\",SUBTITLES=\"subs\"\n\
            /gst/H.z/video.m3u8?audio=0&seconds=12\n";
        assert_eq!(master("H.z", &p, &init, &subs, 0, 12), m);
        let v = "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:10\n\
            #EXT-X-MAP:URI=\"init.mp4?audio=0&seconds=20\"\n#EXTINF:2,\nseg/10.m4s\n#EXTINF:2,\nseg/11.m4s\n#EXT-X-ENDLIST\n";
        assert_eq!(video(&p.line, 10, 0), v);
        assert!(video(&p.line, 99, 0).ends_with("seconds=24\"\n#EXT-X-ENDLIST\n"));
        let s = subtitles(&Line::even(6, 6_023_000_000), 1000);
        assert!(s.contains("SEQUENCE:0\n#EXTINF:6,\n1000/0.vtt\n#EXTINF:0.023,\n1000/1.vtt\n") && s.ends_with("LIST\n\n"), "{s}");
        // перекодирование
        let p = plan(Conf { h264: true, video_bitrate: 900, ..Conf::default() }, one, Line::even(6, 24 * S));
        assert!(master("H", &p, &init, &[], 0, 0).contains("BANDWIDTH=1445000,AVERAGE-BANDWIDTH=1156000,") && !p.line.has_cues());
        assert!(master("H", &p, &init, &[], 0, 0).contains(",VIDEO-RANGE=SDR\n/gst/H/video.m3u8?audio=0\n"));
        // HDR10
        let line = Line::even(6, 24 * S);
        assert!(master("H", &plan(Conf::default(), crate::probe::tests::FILM, line), &init, &[], 0, 0).contains("VIDEO-RANGE=PQ"));
    }
}
