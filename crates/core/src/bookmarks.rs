//! Safari bookmarks, as a device's sync service hands them over (Sync
//! Services' `com.apple.bookmarks` schema: folders and bookmarks, each
//! pointing at its parent folder), and the bookmarks HTML files every
//! browser exports and imports (the old Netscape format).

use plist::{Dictionary, Value};
use std::collections::BTreeMap;

pub const ENTITY: &str = "com.apple.syncservices.RecordEntityName";
pub const FOLDER: &str = "com.apple.bookmarks.Folder";
pub const BOOKMARK: &str = "com.apple.bookmarks.Bookmark";

/// A bookmark or a folder of them.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Folder(String, Vec<Node>),
    Link { title: String, url: String },
}

impl Node {
    /// Every link's URL in and under this node.
    pub fn urls(&self, out: &mut Vec<String>) {
        match self {
            Node::Folder(_, children) => children.iter().for_each(|c| c.urls(out)),
            Node::Link { url, .. } => out.push(url.clone()),
        }
    }

    /// Links in and under this node.
    pub fn count(&self) -> usize {
        match self {
            Node::Folder(_, children) => children.iter().map(Node::count).sum(),
            Node::Link { .. } => 1,
        }
    }
}

fn string(r: &Dictionary, key: &str) -> Option<String> {
    r.get(key).and_then(Value::as_string).map(str::to_owned)
}

/// A relationship: an array of record IDs (or a lone ID).
fn ids(r: &Dictionary, key: &str) -> Vec<String> {
    match r.get(key) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_string).map(str::to_owned).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// The device's bookmarks as a tree: the top-level items.
pub fn from_records(records: &BTreeMap<String, Dictionary>) -> Vec<Node> {
    let entity = |r: &Dictionary| r.get(ENTITY).and_then(Value::as_string).map(str::to_owned);
    // Children of each folder (None: the top level), in a folder's own
    // order when it gives one.
    let mut children: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for (id, r) in records {
        let kind = entity(r);
        if kind.as_deref() != Some(FOLDER) && kind.as_deref() != Some(BOOKMARK) {
            continue;
        }
        let parent = ids(r, "parent").into_iter().next().filter(|p| records.contains_key(p));
        children.entry(parent).or_default().push(id.clone());
    }
    let position = |id: &String| {
        records[id]
            .get("position")
            .and_then(|p| p.as_unsigned_integer().or_else(|| p.as_real().map(|f| f as u64)))
            .unwrap_or(u64::MAX)
    };
    for list in children.values_mut() {
        list.sort_by_key(position);
    }
    for (id, r) in records {
        let order = ids(r, "children");
        if order.is_empty() {
            continue;
        }
        if let Some(list) = children.get_mut(&Some(id.clone())) {
            list.sort_by_key(|c| order.iter().position(|o| o == c).unwrap_or(usize::MAX));
        }
    }
    fn build(
        parent: Option<String>,
        records: &BTreeMap<String, Dictionary>,
        children: &BTreeMap<Option<String>, Vec<String>>,
        depth: usize,
    ) -> Vec<Node> {
        let Some(list) = children.get(&parent) else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|id| {
                let r = &records[id];
                let title = string(r, "name").or_else(|| string(r, "title")).unwrap_or_default();
                if r.get(ENTITY).and_then(Value::as_string) == Some(FOLDER) {
                    // Guards against a parent loop.
                    let inner = if depth < 64 {
                        build(Some(id.clone()), records, children, depth + 1)
                    } else {
                        Vec::new()
                    };
                    Some(Node::Folder(title, inner))
                } else {
                    let url = string(r, "url")?;
                    Some(Node::Link { title, url })
                }
            })
            .collect()
    }
    build(None, records, &children, 0)
}

/// Records for `nodes`, inside the folder `parent` (an existing record ID,
/// or None for the top level), placed from `first_position` on. New
/// records get IDs `<prefix>1`, ... Every record needs a position: a
/// device on iPhone OS 1.x crashes on one without.
pub fn to_records(
    nodes: &[Node],
    parent: Option<&str>,
    first_position: usize,
    prefix: &str,
) -> BTreeMap<String, Dictionary> {
    fn add(
        nodes: &[Node],
        parent: Option<&str>,
        first_position: usize,
        prefix: &str,
        n: &mut usize,
        out: &mut BTreeMap<String, Dictionary>,
    ) {
        for (i, node) in nodes.iter().enumerate() {
            *n += 1;
            let id = format!("{prefix}{n}");
            let mut r = Dictionary::new();
            r.insert("position".into(), Value::Integer(((first_position + i) as u64).into()));
            if let Some(p) = parent {
                r.insert("parent".into(), Value::Array(vec![p.into()]));
            }
            match node {
                Node::Folder(title, children) => {
                    r.insert(ENTITY.into(), FOLDER.into());
                    r.insert("name".into(), title.as_str().into());
                    out.insert(id.clone(), r);
                    add(children, Some(&id), 0, prefix, n, out);
                }
                Node::Link { title, url } => {
                    r.insert(ENTITY.into(), BOOKMARK.into());
                    r.insert("name".into(), title.as_str().into());
                    r.insert("url".into(), url.as_str().into());
                    out.insert(id, r);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    add(nodes, parent, first_position, prefix, &mut 0, &mut out);
    out
}

/// The folder records at the top level, by name.
pub fn top_folders(records: &BTreeMap<String, Dictionary>) -> Vec<(String, String)> {
    records
        .iter()
        .filter(|(_, r)| r.get(ENTITY).and_then(Value::as_string) == Some(FOLDER))
        .filter(|(_, r)| ids(r, "parent").iter().all(|p| !records.contains_key(p)))
        .map(|(id, r)| (id.clone(), string(r, "name").unwrap_or_default()))
        .collect()
}

/// Leaves out links whose URL is in `known`, and folders left empty.
pub fn without(nodes: Vec<Node>, known: &mut std::collections::HashSet<String>) -> Vec<Node> {
    nodes
        .into_iter()
        .filter_map(|n| match n {
            Node::Link { title, url } => known.insert(url.clone()).then_some(Node::Link { title, url }),
            Node::Folder(title, children) => {
                let children = without(children, known);
                (!children.is_empty()).then_some(Node::Folder(title, children))
            }
        })
        .collect()
}

// --- Bookmarks HTML ---

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';').filter(|&e| e < 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let c = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A bookmarks HTML file, as browsers import.
pub fn to_html(nodes: &[Node], title: &str) -> String {
    fn write(nodes: &[Node], depth: usize, out: &mut String) {
        let pad = "    ".repeat(depth);
        for n in nodes {
            match n {
                Node::Folder(name, children) => {
                    out.push_str(&format!("{pad}<DT><H3>{}</H3>\n{pad}<DL><p>\n", escape(name)));
                    write(children, depth + 1, out);
                    out.push_str(&format!("{pad}</DL><p>\n"));
                }
                Node::Link { title, url } => {
                    out.push_str(&format!(
                        "{pad}<DT><A HREF=\"{}\">{}</A>\n",
                        escape(url),
                        escape(title)
                    ));
                }
            }
        }
    }
    let mut out = format!(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>{0}</TITLE>\n<H1>{0}</H1>\n<DL><p>\n",
        escape(title)
    );
    write(nodes, 1, &mut out);
    out.push_str("</DL><p>\n");
    out
}

/// Reads a bookmarks HTML file: folders (`<H3>` followed by a `<DL>`) and
/// links (`<A HREF>`), at the levels the `<DL>`s give.
pub fn parse_html(text: &str) -> Vec<Node> {
    // Stack of open folders; the bottom one is the file itself.
    let mut stack: Vec<(String, Vec<Node>)> = vec![(String::new(), Vec::new())];
    let mut pending: Option<String> = None;
    let mut opened_root = false;
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    while let Some(lt) = lower[at..].find('<') {
        let start = at + lt;
        let Some(gt) = lower[start..].find('>') else { break };
        let tag_end = start + gt + 1;
        let tag = &lower[start + 1..tag_end - 1];
        let name: String = tag.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '/').collect();
        match name.as_str() {
            "h3" => {
                let close = lower[tag_end..].find("</h3").map_or(lower.len(), |e| tag_end + e);
                pending = Some(unescape(text[tag_end..close].trim()));
                at = close;
                continue;
            }
            "dl" => {
                if let Some(folder) = pending.take() {
                    stack.push((folder, Vec::new()));
                } else if opened_root {
                    // A list with no heading: its items go where it is.
                    stack.push((String::new(), Vec::new()));
                } else {
                    opened_root = true;
                }
            }
            "/dl" => {
                if stack.len() > 1 {
                    let (title, children) = stack.pop().unwrap();
                    let parent = &mut stack.last_mut().unwrap().1;
                    if title.is_empty() {
                        parent.extend(children);
                    } else {
                        parent.push(Node::Folder(title, children));
                    }
                }
            }
            "a" => {
                let attrs = &text[start..tag_end];
                let href = attribute(attrs, "href");
                let close = lower[tag_end..].find("</a").map_or(lower.len(), |e| tag_end + e);
                let title = unescape(strip_tags(&text[tag_end..close]).trim());
                if let Some(url) = href.filter(|u| !u.is_empty() && !u.starts_with("place:")) {
                    let title = if title.is_empty() { url.clone() } else { title };
                    stack.last_mut().unwrap().1.push(Node::Link { title, url });
                }
                at = close;
                continue;
            }
            _ => {}
        }
        at = tag_end;
    }
    while stack.len() > 1 {
        let (title, children) = stack.pop().unwrap();
        let parent = &mut stack.last_mut().unwrap().1;
        if title.is_empty() {
            parent.extend(children);
        } else {
            parent.push(Node::Folder(title, children));
        }
    }
    stack.pop().unwrap().1
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in s.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

/// An attribute's value in a tag, quoted or not.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let at = from + at;
        let before = lower[..at].chars().last();
        let after = lower[at + name.len()..].trim_start();
        if before.is_some_and(char::is_whitespace) && after.starts_with('=') {
            let value_start = tag.len() - after.len() + 1;
            let rest = tag[value_start..].trim_start();
            let value = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
                _ => rest.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or(""),
            };
            return Some(unescape(value));
        }
        from = at + name.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_browser_files() {
        let firefox = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks Menu</H1>
<DL><p>
    <DT><A HREF="place:sort=8" >Recent</A>
    <DT><H3 ADD_DATE="1">Toolbar &amp; more</H3>
    <DL><p>
        <DT><A HREF="https://example.com/?a=1&amp;b=2" ADD_DATE="2" ICON="data:x">Example <b>site</b></A>
        <DT><H3>Empty</H3>
        <DL><p>
        </DL><p>
    </DL><p>
    <DT><a href='http://example.org'>example.org</a>
</DL>
"#;
        let nodes = parse_html(firefox);
        assert_eq!(
            nodes,
            vec![
                Node::Folder(
                    "Toolbar & more".into(),
                    vec![
                        Node::Link { title: "Example site".into(), url: "https://example.com/?a=1&b=2".into() },
                        Node::Folder("Empty".into(), vec![]),
                    ]
                ),
                Node::Link { title: "example.org".into(), url: "http://example.org".into() },
            ]
        );
        assert_eq!(parse_html(&to_html(&nodes, "Device bookmarks")), nodes);
    }

    #[test]
    fn records_make_a_tree_and_back() {
        let nodes = vec![
            Node::Folder("News".into(), vec![Node::Link { title: "A".into(), url: "http://a".into() }]),
            Node::Link { title: "B".into(), url: "http://b".into() },
        ];
        let records = to_records(&nodes, None, 0, "new-");
        assert_eq!(records["new-3"].get("position"), Some(&Value::Integer(1u64.into())));
        assert_eq!(records.len(), 3);
        assert_eq!(records["new-2"].get("parent"), Some(&Value::Array(vec!["new-1".into()])));
        assert_eq!(from_records(&records), nodes);
        assert_eq!(top_folders(&records), [("new-1".to_owned(), "News".to_owned())]);
        // Known links and the folders they empty are left out.
        let mut known = ["http://a".to_owned()].into_iter().collect();
        assert_eq!(without(nodes, &mut known), vec![Node::Link { title: "B".into(), url: "http://b".into() }]);
    }
}
