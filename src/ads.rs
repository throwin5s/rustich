//! Strips Twitch's ad segments out of a media playlist.
//!
//! Twitch inserts ads into the HLS playlist itself, so a plain player shows them
//! even though it never loads the web player. Ad segments are recognised the way
//! streamlink does it:
//!
//! * `#EXT-X-DATERANGE` blocks with `CLASS="twitch-stitched-ad"` (or an `ID`
//!   starting with `stitched-ad-`) mark a time range of ads; segments whose
//!   `#EXT-X-PROGRAM-DATE-TIME` falls inside one of those ranges are ads.
//! * `#EXTINF` titles containing "Amazon" are ads.
//!
//! `#EXT-X-TWITCH-PREFETCH` entries are dropped as well, ad or not: Twitch
//! announces the next segments there before they are on the CDN, and a player
//! that starts at the live edge lands on the newest entries of the playlist.
//!
//! The ad segments are dropped, the two remaining halves are joined with an
//! `#EXT-X-DISCONTINUITY` so decoders resync cleanly, and every segment URI is
//! rewritten through `map_uri` (which hands back the local proxy URL plus a
//! stable sequence number of our own, since dropping segments would otherwise
//! leave gaps in `#EXT-X-MEDIA-SEQUENCE`).

use crate::util::{attr, iso8601_to_epoch, parse_attrs};

pub struct Filtered {
    pub playlist: String,
    /// Segments in the upstream playlist, ads included.
    pub upstream_segments: usize,
    /// Segments left after filtering.
    pub segments: usize,
    pub had_ads: bool,
}

pub fn filter(
    src: &str,
    strip_ads: bool,
    mut map_uri: impl FnMut(&str) -> (String, u64),
) -> Filtered {
    let ad_ranges = collect_ad_ranges(src);

    let mut header: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut first_seq: Option<u64> = None;
    let mut upstream_segments = 0;
    let mut segments = 0;
    let mut had_ads = false;

    let mut pdt: Option<f64> = None;
    let mut pdt_line: Option<String> = None;
    let mut duration = 0.0f64;
    let mut title = String::new();
    let mut gap = false;
    let mut discontinuity = false;

    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            pdt = iso8601_to_epoch(rest);
            pdt_line = Some(line.to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (d, t) = match rest.split_once(',') {
                Some((d, t)) => (d, t),
                None => (rest, ""),
            };
            duration = d
                .trim()
                .trim_end_matches(',')
                .parse::<f64>()
                .unwrap_or(0.0);
            title.clear();
            title.push_str(t);
            continue;
        }
        if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = true;
            continue;
        }
        if line.starts_with("#EXT-X-DATERANGE")
            || line.starts_with("#EXT-X-TWITCH-LIVE-SEQUENCE")
            || line.starts_with("#EXT-X-MEDIA-SEQUENCE")
            || line.starts_with("#EXT-X-DISCONTINUITY-SEQUENCE")
        {
            continue;
        }

        let (uri, prefetch) = match line.strip_prefix("#EXT-X-TWITCH-PREFETCH:") {
            Some(uri) => (uri, true),
            None if line.starts_with('#') => {
                if !line.starts_with("#EXTM3U") {
                    header.push(line.to_string());
                }
                continue;
            }
            None => (line, false),
        };

        upstream_segments += 1;
        let seg_duration = if duration > 0.0 { duration } else { 2.0 };

        // `#EXT-X-TWITCH-PREFETCH` is Twitch announcing the next segment before
        // it is on the CDN, and it is not a segment to play yet: a player that
        // starts at the live edge lands on the newest entries of the playlist,
        // and one of those being a segment that does not exist is a failed
        // fetch at the very moment the picture begins. The next reload brings
        // it back as an ordinary segment, a second or two later.
        if prefetch {
            if let Some(start) = pdt {
                pdt = Some(start + seg_duration);
            }
            pdt_line = None;
            discontinuity = false;
            title.clear();
            continue;
        }

        let is_ad = strip_ads
            && (title.to_ascii_lowercase().contains("amazon")
                || match pdt {
                    Some(start) => ad_ranges
                        .iter()
                        .any(|(from, to)| start < *to && start + seg_duration > *from),
                    None => false,
                });

        if is_ad {
            had_ads = true;
            gap = true;
        } else {
            if gap || discontinuity {
                body.push_str("#EXT-X-DISCONTINUITY\n");
            }
            if let Some(line) = &pdt_line {
                body.push_str(line);
                body.push('\n');
            }
            body.push_str(&format!("#EXTINF:{seg_duration:.3},\n"));
            let (url, seq) = map_uri(uri);
            if first_seq.is_none() {
                first_seq = Some(seq);
            }
            body.push_str(&url);
            body.push('\n');
            segments += 1;
            gap = false;
        }

        if let Some(start) = pdt {
            pdt = Some(start + seg_duration);
        }
        pdt_line = None;
        discontinuity = false;
        title.clear();
    }

    let mut out = String::from("#EXTM3U\n");
    if !header.iter().any(|h| h.starts_with("#EXT-X-VERSION")) {
        out.push_str("#EXT-X-VERSION:3\n");
    }
    if !header
        .iter()
        .any(|h| h.starts_with("#EXT-X-TARGETDURATION"))
    {
        out.push_str("#EXT-X-TARGETDURATION:2\n");
    }
    if let Some(seq) = first_seq {
        out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{seq}\n"));
    }
    for tag in &header {
        out.push_str(tag);
        out.push('\n');
    }
    out.push_str(&body);

    Filtered {
        playlist: out,
        upstream_segments,
        segments,
        had_ads,
    }
}

fn collect_ad_ranges(src: &str) -> Vec<(f64, f64)> {
    let mut ranges = Vec::new();

    for raw in src.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("#EXT-X-DATERANGE:") else {
            continue;
        };
        let attrs = parse_attrs(rest);

        let class = attr(&attrs, "CLASS").unwrap_or("");
        let id = attr(&attrs, "ID").unwrap_or("").to_lowercase();
        if !class.eq_ignore_ascii_case("twitch-stitched-ad") && !id.starts_with("stitched-ad-") {
            continue;
        }

        let start = attr(&attrs, "START-DATE").and_then(iso8601_to_epoch);
        let end = attr(&attrs, "END-DATE")
            .and_then(iso8601_to_epoch)
            .or_else(|| {
                let duration: f64 = attr(&attrs, "DURATION")?.parse().ok()?;
                Some(start? + duration)
            });

        if let (Some(start), Some(end)) = (start, end) {
            ranges.push((start, end));
        }
    }

    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(uri: &str) -> (String, u64) {
        let n: u64 = uri.rsplit('/').next().unwrap().len() as u64;
        (format!("http://local/{uri}"), n)
    }

    #[test]
    fn drops_ads_marked_by_daterange() {
        let src = "#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:2\n\
#EXT-X-MEDIA-SEQUENCE:50\n\
#EXT-X-DATERANGE:ID=\"stitched-ad-1\",CLASS=\"twitch-stitched-ad\",START-DATE=\"2024-05-03T12:00:00.000Z\",DURATION=4.0\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T11:59:58.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/a.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:00.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/ad1.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:02.000Z\n\
#EXTINF:2.000,AmazonAd\n\
https://cdn/ad2.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:04.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/b.ts\n";

        let out = filter(src, true, map);
        assert!(out.had_ads);
        assert_eq!(out.upstream_segments, 4);
        assert_eq!(out.segments, 2);
        assert!(out.playlist.contains("http://local/https://cdn/a.ts"));
        assert!(out.playlist.contains("http://local/https://cdn/b.ts"));
        assert!(!out.playlist.contains("ad1.ts"));
        assert!(!out.playlist.contains("ad2.ts"));
        assert!(!out.playlist.contains("DATERANGE"));
        assert_eq!(out.playlist.matches("#EXT-X-DISCONTINUITY").count(), 1);
        assert!(!out.playlist.contains("#EXT-X-MEDIA-SEQUENCE:50"));
    }

    #[test]
    fn drops_prefetch_segments() {
        // Twitch's own shape: ordinary segments, then the next ones announced
        // before they exist.
        let src = "#EXTM3U\n\
#EXT-X-TARGETDURATION:6\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:00.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/a.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:02.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/b.ts\n\
#EXT-X-TWITCH-PREFETCH:https://cdn/c.ts\n\
#EXT-X-TWITCH-PREFETCH:https://cdn/d.ts\n";

        let out = filter(src, true, map);
        assert_eq!(out.segments, 2);
        assert!(out.playlist.contains("https://cdn/b.ts"));
        assert!(!out.playlist.contains("https://cdn/c.ts"));
        assert!(!out.playlist.contains("https://cdn/d.ts"));
    }

    #[test]
    fn keeps_everything_when_disabled() {
        let src = "#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:2\n\
#EXTINF:2.000,AmazonAd\n\
https://cdn/ad.ts\n\
#EXTINF:2.000,live\n\
https://cdn/a.ts\n";
        let out = filter(src, false, map);
        assert_eq!(out.segments, 2);
        assert!(!out.had_ads);
    }

    #[test]
    fn sequence_numbers_are_contiguous() {
        let src = "#EXTM3U\n\
#EXT-X-TARGETDURATION:2\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:00.000Z\n\
#EXTINF:2.000,AmazonAd\n\
https://cdn/ad.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:02.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/a.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-03T12:00:04.000Z\n\
#EXTINF:2.000,live\n\
https://cdn/b.ts\n";
        let mut n = 10u64;
        let out = filter(src, true, |uri| {
            let seq = n;
            n += 1;
            (format!("http://local/{uri}"), seq)
        });
        assert!(out.playlist.contains("#EXT-X-MEDIA-SEQUENCE:10"));
        assert_eq!(out.segments, 2);
    }
}
