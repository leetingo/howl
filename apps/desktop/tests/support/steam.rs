//! Writes Steam's app data as https://github.com/ValveResourceFormat/SteamAppInfo
//! documents it, and pictures for its library cache. The tests of the crate
//! itself take this file too.

/// One app, with what Howl reads of it.
#[derive(Clone, Copy)]
pub struct App {
    pub id: u32,
    pub kind: Option<&'static str>,
    pub name: &'static str,
    pub zh: Option<&'static str>,
}

pub const DOTA: App = App {
    id: 570,
    kind: Some("Game"),
    name: "Dota 2",
    zh: Some("刀塔 2"),
};

pub enum Val {
    Obj(Vec<(&'static str, Val)>),
    Str(&'static str),
    Int(u32),
    /// Any other type, as its tag and its bytes.
    Raw(u8, Vec<u8>),
}

/// The keys as numbers of these strings, or each in its place.
pub type Table = Option<Vec<&'static str>>;

pub fn write(key: &'static str, val: &Val, table: &mut Table, out: &mut Vec<u8>) {
    let tag = match val {
        Val::Obj(_) => 0,
        Val::Str(_) => 1,
        Val::Int(_) => 2,
        Val::Raw(tag, _) => *tag,
    };
    out.push(tag);
    match table {
        None => string(key, out),
        Some(table) => {
            let at = table.iter().position(|k| *k == key).unwrap_or_else(|| {
                table.push(key);
                table.len() - 1
            });
            out.extend((at as u32).to_le_bytes());
        }
    }
    match val {
        Val::Obj(fields) => {
            for (key, val) in fields {
                write(key, val, table, out);
            }
            out.push(8);
        }
        Val::Str(s) => string(s, out),
        Val::Int(n) => out.extend(n.to_le_bytes()),
        Val::Raw(_, bytes) => out.extend(bytes),
    }
}

fn string(s: &str, out: &mut Vec<u8>) {
    out.extend(s.as_bytes());
    out.push(0);
}

/// An app's data: what Howl reads, among decoys of the same keys
/// elsewhere and a value of each other type.
pub fn data(app: &App, table: &mut Table) -> Vec<u8> {
    use Val::{Int, Obj, Raw, Str};
    let mut common = vec![
        ("name", Str(app.name)),
        (
            "associations",
            Obj(vec![("0", Obj(vec![("type", Str("tool"))]))]),
        ),
    ];
    if let Some(zh) = app.zh {
        let names = vec![("english", Str(app.name)), ("schinese", Str(zh))];
        common.push(("name_localized", Obj(names)));
    }
    if let Some(kind) = app.kind {
        common.push(("type", Str(kind)));
    }
    common.push(("gameid", Int(app.id)));
    let config = vec![
        ("name", Str("not the name")),
        ("float", Raw(3, vec![1; 4])),
        ("pointer", Raw(4, vec![1; 4])),
        ("wide", Raw(5, vec![2, 0, 0, 0, b'a', 0, 0, 0])),
        ("color", Raw(6, vec![1; 4])),
        ("u64", Raw(7, vec![1; 8])),
        ("blob", Raw(9, vec![3, 0, 0, 0, 8, 8, 8])),
        ("i64", Raw(10, vec![1; 8])),
    ];
    let root = vec![
        ("appid", Int(app.id)),
        ("common", Obj(common)),
        ("config", Obj(config)),
    ];
    let mut out = Vec::new();
    write("appinfo", &Obj(root), table, &mut out);
    out.push(8);
    out
}

fn u32s(out: &mut Vec<u8>, fields: &[u32]) {
    for field in fields {
        out.extend(field.to_le_bytes());
    }
}

/// The entries of version 40 and 41, and the end of them.
fn entries(datas: &[(u32, Vec<u8>)], out: &mut Vec<u8>) {
    for (id, data) in datas {
        u32s(out, &[*id, 60 + data.len() as u32]);
        // State, update time, token, two hashes and the change number.
        out.extend([0xAB; 60]);
        out.extend(data);
    }
    u32s(out, &[0]);
}

pub fn v40_of(datas: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    u32s(&mut out, &[0x0756_4428, 1]);
    entries(datas, &mut out);
    out
}

pub fn v40(apps: &[App]) -> Vec<u8> {
    let datas: Vec<_> = (apps.iter()).map(|a| (a.id, data(a, &mut None))).collect();
    v40_of(&datas)
}

pub fn v41(apps: &[App]) -> Vec<u8> {
    let mut table = Some(Vec::new());
    let datas: Vec<_> = (apps.iter()).map(|a| (a.id, data(a, &mut table))).collect();
    let mut body = Vec::new();
    entries(&datas, &mut body);
    let mut out = Vec::new();
    u32s(&mut out, &[0x0756_4429, 1]);
    out.extend((16 + body.len() as u64).to_le_bytes());
    out.extend(body);
    let table = table.unwrap();
    u32s(&mut out, &[table.len() as u32]);
    table.iter().for_each(|s| string(s, &mut out));
    out
}

/// One shard of version 42, which holds `apps`.
pub fn v42(apps: &[App]) -> Vec<u8> {
    let mut table = Some(Vec::new());
    let (mut index, mut body) = (Vec::new(), Vec::new());
    for app in apps {
        let data = data(app, &mut table);
        // The change number, time, token, state, hash and values taken
        // from the data, the last of them a text.
        let summary = [vec![0xCD; 66], b"CN\0".to_vec()].concat();
        let (at, size) = (body.len() as u32, 20 + data.len() as u32);
        u32s(&mut index, &[app.id, at, size, summary.len() as u32]);
        index.extend(summary);
        body.extend([0xEF; 20]);
        body.extend(data);
    }
    let table = table.unwrap();
    let mut strings = Vec::new();
    table.iter().for_each(|s| string(s, &mut strings));
    let mut out = Vec::new();
    let sizes = [index.len(), table.len(), strings.len(), body.len()].map(|n| n as u32);
    u32s(&mut out, &[0x0756_442A, 1, 0, 256, apps.len() as u32]);
    u32s(&mut out, &sizes);
    u32s(&mut out, &[0, 0]);
    [out, index, strings, body].concat()
}

/// A grey baseline JPEG of these sides, which any decoder shows.
pub fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
    out.extend([1; 64]);
    out.extend([0xFF, 0xC0, 0, 11, 8]);
    out.extend(height.to_be_bytes());
    out.extend(width.to_be_bytes());
    out.extend([1, 1, 0x11, 0]);
    // One code each, `0`: no change of the block's grey, and its end.
    for table in [0x00, 0x10] {
        out.extend([0xFF, 0xC4, 0, 20, table, 1]);
        out.extend([0; 16]);
    }
    out.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0]);
    let blocks = usize::from(width.div_ceil(8)) * usize::from(height.div_ceil(8));
    out.resize(out.len() + blocks.div_ceil(4), 0);
    out.extend([0xFF, 0xD9]);
    out
}
