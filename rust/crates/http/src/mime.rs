//! Тип файла по расширению: плееры и телевизоры выбирают по нему, чем открывать.

pub const OTHER: &str = "application/octet-stream";

pub fn of(path: &str) -> &'static str {
    let ext = path.rsplit(['/', '.']).next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mkv" | "mpv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "avi" => "video/avi",
        "ts" | "m2ts" | "mts" => "video/mpeg",
        "mov" | "qt" => "video/x-quicktime",
        "webm" => "video/webm",
        "mpeg" | "mpg" | "mpe" => "video/mpeg",
        "vob" => "video/x-ms-vob",
        "ogv" => "video/ogg",
        "fli" => "video/fli",
        "dv" | "dif" => "video/dv",
        "rmvb" => "application/vnd.rn-realmedia-vbr",
        "mp3" | "mp2" | "mpga" | "mpega" | "m4a" => "audio/mpeg",
        "flac" => "audio/flac",
        "aac" => "audio/x-aac",
        "ogg" | "oga" | "spx" => "audio/ogg",
        "opus" => "audio/opus",
        "weba" => "audio/weba",
        "ape" => "audio/x-ape",
        "wav" => "audio/x-wav",
        "dsd" | "dsf" | "dff" => "audio/dsd",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "srt" => "text/srt; charset=utf-8",
        "smi" => "text/smi; charset=utf-8",
        "ssa" => "text/ssa; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        _ => OTHER,
    }
}
