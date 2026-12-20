//! `TraktorNmlParser.Models.Track` and `CuePoint` (traktor-nml-parser 0.0.11),
//! read from a COLLECTION/ENTRY exactly as `Track.FromXml` reads it.
//!
//! Serialised as the collection snapshot stores them: PascalCase properties,
//! nulls left out, the cue type as its number.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::NmlError;
use super::xml::Element;

/// Traktor's CUE_V2 TYPE. Any other number is kept as is, the way the C# enum cast keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CuePointType {
    /// TYPE missing or not a number (-1).
    Unknown,
    Cue,
    FadeIn,
    FadeOut,
    Load,
    AutoGrid,
    Loop,
    Other(i32),
}

impl From<i32> for CuePointType {
    fn from(n: i32) -> Self {
        match n {
            -1 => Self::Unknown,
            0 => Self::Cue,
            1 => Self::FadeIn,
            2 => Self::FadeOut,
            3 => Self::Load,
            4 => Self::AutoGrid,
            5 => Self::Loop,
            other => Self::Other(other),
        }
    }
}

impl From<CuePointType> for i32 {
    fn from(t: CuePointType) -> Self {
        match t {
            CuePointType::Unknown => -1,
            CuePointType::Cue => 0,
            CuePointType::FadeIn => 1,
            CuePointType::FadeOut => 2,
            CuePointType::Load => 3,
            CuePointType::AutoGrid => 4,
            CuePointType::Loop => 5,
            CuePointType::Other(n) => n,
        }
    }
}

impl Serialize for CuePointType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i32((*self).into())
    }
}

impl<'de> Deserialize<'de> for CuePointType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        i32::deserialize(deserializer).map(Self::from)
    }
}

/// One CUE_V2. START and LEN are milliseconds; HOTCUE is a 0-based slot, -1 for none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CuePoint {
    pub start: f64,
    #[serde(rename = "Type")]
    pub kind: CuePointType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub hotcue: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<i32>,
}

impl CuePoint {
    /// `CuePoint.FromXml`. HOTCUE is required: a cue without it fails the whole collection, as in .NET.
    pub(crate) fn from_xml(e: &Element) -> Result<Self, NmlError> {
        Ok(Self {
            start: xml_double(e, "START")?.unwrap_or(0.0),
            kind: e
                .attr("TYPE")
                .and_then(|t| t.trim().parse::<i32>().ok())
                .map_or(CuePointType::Unknown, CuePointType::from),
            name: e.attr("NAME").map(str::to_owned),
            hotcue: xml_int(e, "HOTCUE")?.ok_or(NmlError::MissingAttribute {
                element: "CUE_V2",
                attribute: "HOTCUE",
            })?,
            length: xml_double(e, "LEN")?,
            order: xml_int(e, "DISPL_ORDER")?,
            repeats: xml_int(e, "REPEATS")?,
        })
    }
}

/// A collection track, as the parser models it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Track {
    /// DIR + FILE, normalised by [`normalize_path`]. Empty for a streaming track.
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// INFO RATING: Traktor's free-text "Comment 2", not the stars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playtime: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playtime_float: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_art_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<i32>,
    /// INFO FILESIZE, in KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<i32>,
    /// Ordered by start (stable).
    #[serde(default)]
    pub cue_points: Vec<CuePoint>,
}

impl Track {
    /// `Track.FromXml`.
    pub(crate) fn from_xml(entry: &Element) -> Result<Self, NmlError> {
        let path = entry.element("LOCATION").map_or_else(String::new, |l| {
            normalize_path(&format!(
                "{}{}",
                l.attr("DIR").unwrap_or(""),
                l.attr("FILE").unwrap_or("")
            ))
        });

        let mut cue_points = entry
            .elements("CUE_V2")
            .map(CuePoint::from_xml)
            .collect::<Result<Vec<_>, _>>()?;
        cue_points.sort_by(|a, b| crate::text::cmp_f64(a.start, b.start));

        let info = entry.element("INFO");
        let tempo = entry.element("TEMPO");
        let info_str = |name: &str| info.and_then(|i| i.attr(name)).map(str::to_owned);
        let info_int = |name: &'static str| info.map_or(Ok(None), |i| xml_int(i, name));

        Ok(Self {
            path,
            title: entry.attr("TITLE").map(str::to_owned),
            artist: entry.attr("ARTIST").map(str::to_owned),
            comment: info_str("COMMENT"),
            rating: info_str("RATING"),
            bpm: match tempo {
                #[allow(clippy::cast_possible_truncation)] // XmlConvert.ToSingle
                Some(t) => xml_double(t, "BPM")?.map(|b| b as f32),
                None => None,
            },
            genre: info_str("GENRE"),
            key: info_str("KEY"),
            bitrate: info_int("BITRATE")?,
            playtime: info_int("PLAYTIME")?,
            playtime_float: info.map_or(Ok(None), |i| xml_double(i, "PLAYTIME_FLOAT"))?,
            label: info_str("LABEL"),
            cover_art_id: info_str("COVERARTID"),
            import_date: info_str("IMPORT_DATE"),
            flags: info_int("FLAGS")?,
            file_size: info_int("FILESIZE")?,
            cue_points,
        })
    }
}

/// The parser's path rule, shared by `Track.Path`, playlist keys and the app's
/// own lookups: "Macintosh HD/" removed, every ":" removed, leading "/" trimmed.
/// `DIR="/:Music/:Sets/:" FILE="alpha.wav"` is "Music/Sets/alpha.wav".
#[must_use]
pub fn normalize_path(dir_and_file: &str) -> String {
    dir_and_file
        .replace("Macintosh HD/", "")
        .replace(':', "")
        .trim_start_matches('/')
        .to_owned()
}

/// `XmlConvert` trims only these.
fn xml_trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r'])
}

/// `(int?)attribute`: absent is `None`, present but not an Int32 is an error.
pub(crate) fn xml_int(e: &Element, name: &'static str) -> Result<Option<i32>, NmlError> {
    e.attr(name)
        .map(|v| {
            xml_trim(v).parse::<i32>().map_err(|_| NmlError::BadNumber {
                attribute: name,
                value: v.to_owned(),
            })
        })
        .transpose()
}

/// `(double?)attribute`: `XmlConvert.ToDouble`, which also reads INF, -INF and NaN.
pub(crate) fn xml_double(e: &Element, name: &'static str) -> Result<Option<f64>, NmlError> {
    e.attr(name)
        .map(|v| {
            let t = xml_trim(v);
            let bad = || NmlError::BadNumber {
                attribute: name,
                value: v.to_owned(),
            };
            match t {
                "INF" => Ok(f64::INFINITY),
                "-INF" => Ok(f64::NEG_INFINITY),
                "NaN" => Ok(f64::NAN),
                // Rust also reads "inf" and "nan" in any case; XmlConvert does not.
                _ if t.chars().any(|c| c.is_alphabetic() && c != 'e' && c != 'E') => Err(bad()),
                _ => t.parse::<f64>().map_err(|_| bad()),
            }
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nml::xml;

    #[test]
    fn paths_follow_the_parser_rule() {
        for (dir_file, expected) in [
            ("/:Music/:Sets/:alpha.wav", "Music/Sets/alpha.wav"),
            ("Macintosh HD/:Music/:x.mp3", "Music/x.mp3"),
            (
                "TONIPIONEER/:Music/:usb-anthem.mp3",
                "TONIPIONEER/Music/usb-anthem.mp3",
            ),
            ("", ""),
        ] {
            assert_eq!(normalize_path(dir_file), expected);
        }
    }

    #[test]
    fn reads_an_entry_like_track_from_xml() {
        let root = xml::parse(
            r#"<ENTRY TITLE="T" ARTIST="A">
                 <LOCATION DIR="/:Music/:" FILE="x.wav" VOLUME="Macintosh HD"/>
                 <INFO BITRATE=" 320000 " PLAYTIME_FLOAT="245.5" COMMENT="c" FILESIZE="80"/>
                 <TEMPO BPM="128.000061"/>
                 <CUE_V2 TYPE="5" START="500.0" LEN="400.0" HOTCUE="2" NAME="n.n."/>
                 <CUE_V2 TYPE="x" START="INF" HOTCUE="-1"/>
                 <CUE_V2 TYPE="3" START="300.0" HOTCUE="1"/>
               </ENTRY>"#,
        )
        .unwrap();
        let t = Track::from_xml(&root).unwrap();
        assert_eq!(t.path, "Music/x.wav");
        assert_eq!(t.bitrate, Some(320_000));
        assert_eq!(t.bpm, Some(128.000_06));
        let kinds: Vec<_> = t.cue_points.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [
                CuePointType::Load,
                CuePointType::Loop,
                CuePointType::Unknown
            ]
        );
    }

    #[test]
    fn a_cue_without_hotcue_or_a_bad_number_fails() {
        let no_hotcue = xml::parse(r#"<ENTRY><CUE_V2 TYPE="0" START="1"/></ENTRY>"#).unwrap();
        assert!(Track::from_xml(&no_hotcue).is_err());
        let bad = xml::parse(r#"<ENTRY><INFO PLAYTIME="1.5"/></ENTRY>"#).unwrap();
        assert!(Track::from_xml(&bad).is_err());
        let inf = xml::parse(r#"<ENTRY><INFO PLAYTIME_FLOAT="inf"/></ENTRY>"#).unwrap();
        assert!(Track::from_xml(&inf).is_err());
    }
}
