//! A file of a project for a web view of a panel, read in parts by an action of the panel's addon.
//! `partUrl` in `boot.js` writes the URL. A video or audio element asks with `Range` and gets one
//! part for each request. An `img` and a PDF viewer ask without it and need the whole file.

use std::path::{Component, Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use serde_json::{Map, Value};

/// A whole file is in the memory of this client and of the web view.
const MOST_WHOLE: u64 = 64 << 20;

/// What the web view gets.
pub struct Part {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Part {
    /// No file. The text is for whoever reads the log of the web view.
    pub fn failed(status: u16, text: &str) -> Part {
        Part {
            status,
            headers: vec![("Content-Type", "text/plain; charset=utf-8".into())],
            body: text.into(),
        }
    }
}

/// What the page wrote into the URL.
#[derive(Deserialize)]
struct Asked {
    action: String,
    /// The action gets it with `offset`, the first byte that it reads.
    input: Map<String, Value>,
    #[serde(rename = "type")]
    kind: String,
}

/// The first line that the action prints. The base64 of the bytes from `offset` to `next` follows.
#[derive(Deserialize)]
pub(crate) struct Head {
    size: u64,
    next: u64,
}

pub struct Ask {
    asked: Asked,
    /// The first byte, and the last one if the web view named it.
    range: Option<(u64, Option<u64>)>,
}

impl Ask {
    /// `path` is `/part/` and the hex of the JSON. `None`: no such URL, or a type that a web view
    /// could run as a page.
    pub fn new(path: &str, range: Option<&str>) -> Option<Ask> {
        let hex = path.strip_prefix("/part/")?;
        let bytes: Option<Vec<u8>> =
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
        let asked: Asked = serde_json::from_slice(&bytes?).ok()?;
        let shown = ["image/", "video/", "audio/"].iter().any(|kind| asked.kind.starts_with(kind))
            || asked.kind == "application/pdf";
        let plain = asked.kind.bytes().all(|b| b.is_ascii_alphanumeric() || b"/+-.".contains(&b));
        (shown && plain && asked.action == "part").then(|| Ask { asked, range: range.and_then(first_range) })
    }

    /// `run` runs the action with an input and gives what it printed.
    pub fn read(self, run: impl Fn(&str, Value) -> Result<String, String>) -> Part {
        let part = |offset| one(&run, &self.asked.action, &self.asked.input, offset);
        let mut headers = vec![
            ("Content-Type", self.asked.kind.clone()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Accept-Ranges", "bytes".into()),
            // The file can change, and the URL stays the same.
            ("Cache-Control", "no-store".into()),
        ];
        // An SVG is a page of its own in a frame. There it runs nothing.
        if self.asked.kind == "image/svg+xml" {
            headers.push(("Content-Security-Policy", "sandbox".into()));
        }
        let (status, body) = match self.range {
            Some((first, last)) => {
                let (head, mut bytes) = match part(first) {
                    Ok(read) => read,
                    Err(text) => return Part::failed(404, &text),
                };
                // The web view counts on no more than it asked for.
                let most = last.map_or(u64::MAX, |last| last.saturating_sub(first).saturating_add(1));
                bytes.truncate(usize::try_from(most).unwrap_or(usize::MAX));
                if bytes.is_empty() {
                    headers.push(("Content-Range", format!("bytes */{}", head.size)));
                    return Part { status: 416, headers, body: vec![] };
                }
                let end = first + bytes.len() as u64 - 1;
                headers.push(("Content-Range", format!("bytes {first}-{end}/{}", head.size)));
                (206, bytes)
            }
            None => {
                let mut body = vec![];
                loop {
                    let (head, bytes) = match part(body.len() as u64) {
                        Ok(read) => read,
                        Err(text) => return Part::failed(404, &text),
                    };
                    if head.size.max((body.len() + bytes.len()) as u64) > MOST_WHOLE {
                        return Part::failed(
                            413,
                            "The file has more than 64 MiB, the most that is shown whole.",
                        );
                    }
                    // A file that shrinks meanwhile ends with an empty part.
                    let last = bytes.is_empty() || head.next >= head.size;
                    body.extend(bytes);
                    if last {
                        break (200, body);
                    }
                }
            }
        };
        headers.push(("Content-Length", body.len().to_string()));
        Part { status, headers, body }
    }
}

/// `bytes=FIRST-` or `bytes=FIRST-LAST`.
// `bytes=-N` and a list of ranges read as no range, so the web view gets the whole file,
// which a server may do.
fn first_range(header: &str) -> Option<(u64, Option<u64>)> {
    let (first, last) = header.strip_prefix("bytes=")?.split_once('-')?;
    let last = match last {
        "" => None,
        last => Some(last.parse().ok()?),
    };
    Some((first.parse().ok()?, last))
}

/// Where `relative`, a path that a panel gave, is in the project folder `root`. `None`: it would leave
/// the folder, also through a link. Never canonical: the Windows shell refuses such a path.
pub fn inside(root: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
    let place = root.join(path);
    let within = place.parent()?.canonicalize().ok()?.starts_with(root.canonicalize().ok()?);
    (plain && path.file_name().is_some() && within).then_some(place)
}

/// The bytes of a file from `offset`, as far as one run of the action gives them.
pub(crate) fn one(
    run: &impl Fn(&str, Value) -> Result<String, String>,
    action: &str,
    input: &Map<String, Value>,
    offset: u64,
) -> Result<(Head, Vec<u8>), String> {
    let mut input = input.clone();
    input.insert("offset".into(), offset.into());
    let out = run(action, Value::Object(input))?;
    let (head, data) = out.split_once('\n').unwrap_or((&out, ""));
    let head = serde_json::from_str(head).map_err(|_| head.to_owned())?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim_end());
    Ok((head, bytes.map_err(|e| format!("the part is no base64: {e}"))?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four bytes in parts of three, as an action gives them.
    fn four(_: &str, input: Value) -> Result<String, String> {
        let offset = input["offset"].as_u64().unwrap() as usize;
        let part = &b"abcd"[offset.min(4)..(offset + 3).min(4)];
        let data = base64::engine::general_purpose::STANDARD.encode(part);
        Ok(format!("{}\n{data}", serde_json::json!({ "size": 4, "next": offset + part.len() })))
    }

    fn ask(kind: &str, range: Option<&str>) -> Option<Ask> {
        let json =
            serde_json::json!({ "action": "part", "input": { "path": "a" }, "type": kind }).to_string();
        let hex: String = json.bytes().map(|b| format!("{b:02x}")).collect();
        Ask::new(&format!("/part/{hex}"), range)
    }

    #[test]
    fn a_range_gets_one_part_and_no_range_the_whole_file() {
        let header = |part: &Part, name| part.headers.iter().find(|h| h.0 == name).map(|h| h.1.clone());
        let part = ask("video/mp4", Some("bytes=1-")).unwrap().read(four);
        assert_eq!((part.status, part.body.as_slice()), (206, &b"bcd"[..]));
        assert_eq!(header(&part, "Content-Range").unwrap(), "bytes 1-3/4");
        let part = ask("video/mp4", Some("bytes=0-1")).unwrap().read(four);
        assert_eq!(
            (part.body.as_slice(), header(&part, "Content-Range").unwrap()),
            (&b"ab"[..], "bytes 0-1/4".into())
        );
        assert_eq!(ask("video/mp4", Some("bytes=4-")).unwrap().read(four).status, 416);
        let whole = ask("image/svg+xml", None).unwrap().read(four);
        assert_eq!((whole.status, whole.body.as_slice()), (200, &b"abcd"[..]));
        assert_eq!(header(&whole, "Content-Security-Policy").unwrap(), "sandbox");
        assert!(ask("text/html", None).is_none() && ask("image/png; x", None).is_none());
        assert_eq!(ask("image/png", None).unwrap().read(|_, _| Err("gone".into())).status, 404);
    }

    #[test]
    fn a_revealed_path_stays_in_the_project() {
        let root = std::env::temp_dir();
        assert_eq!(inside(&root, "a.txt"), Some(root.join("a.txt")));
        assert!(
            inside(&root, "../a").is_none()
                && inside(&root, "/etc/hosts").is_none()
                && inside(&root, "").is_none()
        );
    }
}
