//! Minimal HLS handling for "watching" a stream without downloading it.
//!
//! Twitch answers playlist requests for offline channels or bad tokens with a
//! JSON error instead of a playlist; that is detected here.

use serde_json::Value;

use crate::error::ProtocolError;

/// Twitch returns `[{"error": "..."}]` or `{"error": "..."}` as text.
fn json_error(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let object = match &value {
        Value::Array(items) => items.first()?,
        other => other,
    };
    let message = object.get("error")?.as_str()?;
    Some(message.to_owned())
}

pub fn usher_url(login: &str, signature: &str, token: &str) -> String {
    format!("https://usher.ttvnw.net/api/channel/hls/{login}.m3u8?sig={signature}&token={token}")
}

/// The master playlist lists qualities best to worst; the last URL is the
/// cheapest one, which is all we need.
pub fn lowest_quality_url(master: &str) -> Result<String, ProtocolError> {
    if let Some(error) = json_error(master) {
        return Err(ProtocolError::Api(error));
    }
    master
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("http"))
        .map(str::to_owned)
        .ok_or_else(|| ProtocolError::missing("master playlist", "stream url"))
}

/// Segment URLs of a media playlist (about 15 segments of ~2 s).
pub fn segment_urls(media: &str) -> Result<Vec<String>, ProtocolError> {
    if let Some(error) = json_error(media) {
        return Err(ProtocolError::Api(error));
    }
    let urls: Vec<String> = media
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("http"))
        .map(str::to_owned)
        .collect();
    if urls.is_empty() {
        Err(ProtocolError::missing("media playlist", "segments"))
    } else {
        Ok(urls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=6000000\nhttps://video.example/chunked.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=160000\nhttps://video.example/audio_only.m3u8\n";
    const MEDIA: &str = "#EXTM3U\n#EXTINF:2.0,live\nhttps://video.example/1.ts\n#EXTINF:2.0,live\nhttps://video.example/2.ts\n";

    #[test]
    fn picks_last_quality() {
        assert_eq!(
            lowest_quality_url(MASTER).ok().as_deref(),
            Some("https://video.example/audio_only.m3u8")
        );
    }

    #[test]
    fn lists_segments() {
        assert_eq!(segment_urls(MEDIA).map(|v| v.len()).ok(), Some(2));
    }

    #[test]
    fn json_error_is_reported_not_parsed_as_playlist() {
        let err = lowest_quality_url(r#"[{"error":"Not Found"}]"#);
        assert!(matches!(err, Err(ProtocolError::Api(m)) if m == "Not Found"));
        assert!(matches!(
            segment_urls(r#"{"error":"x"}"#),
            Err(ProtocolError::Api(_))
        ));
    }

    #[test]
    fn empty_playlist_is_an_error() {
        assert!(segment_urls("#EXTM3U\n").is_err());
    }
}
