//! Настройки перекодирования. Поля и обычные значения — как у TorrServer: их же показывает и меняет
//! `/gst/settings`. Присланное приложением лежит в `transcode.json`, строки раздела `[transcode]`
//! файла настроек главнее.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

const FILE: &str = "transcode.json";

/// Поля GStreamer (`GSTVersion`, `GSTPath`), `Source` и `SegmentDiff` приложения присылают, но здесь они
/// ничего не меняют: путь к программе по сети не задают.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Conf {
    #[serde(rename = "GSTVersion")]
    pub gst_version: f64,
    #[serde(rename = "GSTPath")]
    pub gst_path: String,
    pub source: String,
    /// Сколько ffmpeg работает сразу.
    pub max_tasks: i64,
    /// Через сколько минут без запросов забыть зрителя (и ещё 20, как у TorrServer).
    pub inactive_minutes: i64,
    #[serde(rename = "AACBitrateKbps")]
    pub aac_bitrate: i64,
    /// 0 — как в фильме.
    #[serde(rename = "AACChannels")]
    pub aac_channels: i64,
    #[serde(rename = "AACSamplerate")]
    pub aac_rate: i64,
    pub segment_seconds: i64,
    pub segment_diff: i64,
    pub subtitles: bool,
    #[serde(rename = "TranscodeH264")]
    pub h264: bool,
    #[serde(rename = "TranscodeH265")]
    pub h265: bool,
    #[serde(rename = "TranscodeAV1")]
    pub av1: bool,
    #[serde(rename = "TranscodeVP9")]
    pub vp9: bool,
    #[serde(rename = "TranscodeVP8")]
    pub vp8: bool,
    #[serde(rename = "TranscodeAVI")]
    pub avi: bool,
    #[serde(rename = "HDRToSDR")]
    pub hdr: bool,
    pub hardware_acceleration: bool,
    #[serde(rename = "UseGPU")]
    pub gpu: bool,
    #[serde(rename = "X264Ultrafast")]
    pub fast: bool,
    pub video_bitrate: i64,
    /// Какой звук отдавать как есть, кроме AAC. Есть только в файле настроек.
    #[serde(skip)]
    pub keep_audio: Vec<&'static str>,
}

/// Больше не бывает, что бы ни стояло в `MaxTasks`.
pub const RUNS: usize = 16;

/// Звук, который можно положить в MP4 без перекодирования: имя у ffprobe и у браузера.
pub const AUDIO: [(&str, &str); 5] = [("ac3", "ac-3"), ("eac3", "ec-3"), ("opus", "opus"), ("flac", "fLaC"), ("mp3", "mp4a.40.34")];

impl Default for Conf {
    fn default() -> Conf {
        Conf {
            gst_version: 1.22,
            gst_path: String::new(),
            source: "stream".into(),
            max_tasks: 4,
            inactive_minutes: 5,
            aac_bitrate: 256,
            aac_channels: 0,
            aac_rate: 0,
            segment_seconds: 6,
            segment_diff: 20,
            subtitles: true,
            h264: false,
            h265: false,
            av1: false,
            vp9: false,
            vp8: false,
            avi: false,
            hdr: false,
            hardware_acceleration: true,
            gpu: true,
            fast: false,
            video_bitrate: 10_000,
            keep_audio: vec![],
        }
    }
}

impl Conf {
    /// Негодное заменяет обычным, как TorrServer, а слишком большое — пределом: числа уходят в ключи ffmpeg.
    pub fn tidy(mut self) -> Conf {
        let d = Conf::default();
        let fit = |v: i64, or: i64, lo: i64, hi: i64| if v <= 0 { or } else { v.clamp(lo, hi) };
        self.max_tasks = self.max_tasks.clamp(0, RUNS as i64);
        self.inactive_minutes = fit(self.inactive_minutes, d.inactive_minutes, 1, 24 * 60);
        self.aac_bitrate = fit(self.aac_bitrate, d.aac_bitrate, 16, 1024);
        self.aac_channels = self.aac_channels.clamp(0, 8);
        self.aac_rate = fit(self.aac_rate, 0, 7350, 96_000);
        self.segment_seconds = fit(self.segment_seconds, d.segment_seconds, 1, 60);
        self.segment_diff = self.segment_diff.clamp(0, 1 << 20);
        self.video_bitrate = fit(self.video_bitrate, d.video_bitrate, 100, 200_000);
        self.source = if self.source.trim().eq_ignore_ascii_case("play") { "play" } else { "stream" }.into();
        (self.gst_version, self.gst_path) = (d.gst_version, d.gst_path);
        self
    }

    pub fn runs(&self) -> usize {
        if self.max_tasks == 0 { RUNS } else { self.max_tasks as usize }
    }

    /// Строки раздела `[transcode]`. Пустая — не задано.
    pub fn with_lines(mut self, set: &HashMap<String, String>) -> Result<Conf, String> {
        let words = |v: &str| v.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect::<Vec<_>>();
        for (k, v) in set.iter().filter(|(_, v)| !v.trim().is_empty()) {
            let bad = |why: &str| format!("[transcode] {k} = {v}: {why}");
            let num = |lo: i64, hi: i64| {
                let n = v.trim().parse().ok().filter(|n| (lo..=hi).contains(n));
                n.ok_or_else(|| bad(&format!("нужно число от {lo} до {hi}")))
            };
            let yes = || match v.trim().to_lowercase().chars().next() {
                Some('y') => Ok(true),
                Some('n') => Ok(false),
                _ => Err(bad("нужно yes или no")),
            };
            match k.as_str() {
                "convert" => {
                    (self.h264, self.h265, self.av1, self.vp9, self.vp8, self.avi, self.hdr) = Default::default();
                    for w in words(v) {
                        match w.as_str() {
                            "no" => {}
                            "h264" => self.h264 = true,
                            "h265" | "hevc" => self.h265 = true,
                            "av1" => self.av1 = true,
                            "vp9" => self.vp9 = true,
                            "vp8" => self.vp8 = true,
                            "avi" => self.avi = true,
                            "hdr" => self.hdr = true,
                            w => return Err(bad(&format!("не знаю {w}, есть: h264, h265, av1, vp9, vp8, avi, hdr, no"))),
                        }
                    }
                }
                "keep_audio" => {
                    self.keep_audio.clear();
                    for w in words(v).iter().filter(|w| *w != "no") {
                        let one = AUDIO.iter().find(|(n, _)| n == w);
                        self.keep_audio.push(one.ok_or_else(|| bad(&format!("не знаю {w}, есть: ac3, eac3, opus, flac, mp3, no")))?.0);
                    }
                }
                "bitrate" => self.video_bitrate = num(100, 200_000)?,
                "audio_bitrate" => self.aac_bitrate = num(16, 1024)?,
                "audio_channels" => self.aac_channels = num(0, 8)?,
                "gpu" => (self.gpu, self.hardware_acceleration) = (yes()?, yes()?),
                "fast" => self.fast = yes()?,
                "subtitles" => self.subtitles = yes()?,
                "max" => self.max_tasks = num(1, RUNS as i64)?,
                _ => return Err(bad("нет такой настройки")),
            }
        }
        Ok(self)
    }

    /// То, что прислало приложение, а если нового сервера ещё не настраивали — настройки TorrServer.
    pub fn load(dir: &Path) -> Conf {
        let read = |name: &str| std::fs::read(dir.join(name)).ok();
        if let Some(b) = read(FILE) {
            return serde_json::from_slice(&b).unwrap_or_else(|e| {
                ts_sys::log!("{FILE} не разобран, действуют обычные настройки перекодирования: {e}");
                Conf::default()
            });
        }
        let old: serde_json::Value = read("settings.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let found = ["gstreamer", "GStreamer", "gst"].iter().find_map(|k| old.get(k)).cloned();
        found.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    /// `None` — вернуть обычные.
    pub fn save(dir: &Path, conf: Option<&Conf>) -> Result<(), String> {
        let b = serde_json::to_vec_pretty(conf.unwrap_or(&Conf::default())).map_err(|e| e.to_string())?;
        ts_sys::save(&dir.join(FILE), &b).map_err(|e| format!("{FILE}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_torrserver() {
        // часть полей: остальные обычные, лишние не мешают
        let c: Conf = serde_json::from_str(
            r#"{"TranscodeVP9":true,"VideoBitrate":900,"AACChannels":-3,"SegmentSeconds":0,"GSTPath":"\\\\evil\\x","MaxTasks":-1,"X":1,"Source":" PLAY "}"#,
        )
        .unwrap();
        let c = c.tidy();
        assert!(c.vp9 && !c.h264 && c.subtitles && c.gst_path.is_empty());
        assert_eq!((c.video_bitrate, c.aac_channels, c.segment_seconds, c.runs(), c.source.as_str()), (900, 0, 6, RUNS, "play"));
        let big: Conf = serde_json::from_str(r#"{"VideoBitrate":9999999999,"AACSamplerate":1,"SegmentSeconds":99999}"#).unwrap();
        let big = big.tidy();
        assert_eq!((big.video_bitrate, big.aac_rate, big.segment_seconds), (200_000, 7350, 60));
        let v = serde_json::to_value(Conf::default()).unwrap();
        for k in
            ["GSTVersion", "AACBitrateKbps", "AACSamplerate", "TranscodeH265", "HDRToSDR", "UseGPU", "X264Ultrafast", "InactiveMinutes"]
        {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(v.as_object().unwrap().len(), 22);
    }

    #[test]
    fn lines() {
        let set = |k: &str, v: &str| HashMap::from([(k.to_string(), v.to_string())]);
        let c = Conf { h264: true, ..Conf::default() }.with_lines(&set("convert", "H265, hdr")).unwrap();
        assert!(!c.h264 && c.h265 && c.hdr);
        assert_eq!(Conf::default().with_lines(&set("keep_audio", "ac3, eac3")).unwrap().keep_audio, ["ac3", "eac3"]);
        assert_eq!(Conf::default().with_lines(&set("convert", "")).unwrap(), Conf::default());
        for (k, v) in [("convert", "-i /etc/passwd"), ("bitrate", "9 -f"), ("max", "0"), ("gpu", "1"), ("keep_audio", "dts"), ("x", "1")] {
            assert!(Conf::default().with_lines(&set(k, v)).is_err(), "{k}");
        }
    }

    #[test]
    fn kept_on_disk() {
        let dir = std::env::temp_dir().join(format!("ts-transcode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"BitTorr":{},"gstreamer":{"TranscodeH265":true}}"#).unwrap();
        assert!(Conf::load(&dir).h265, "настройки TorrServer");
        let mine = Conf { vp8: true, ..Conf::default() };
        Conf::save(&dir, Some(&mine)).unwrap();
        assert_eq!(Conf::load(&dir), mine);
        Conf::save(&dir, None).unwrap();
        assert_eq!(Conf::load(&dir), Conf::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
