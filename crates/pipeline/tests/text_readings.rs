//! The name and file paths of a prepared torrent whose fields are in
//! more than one encoding: each field that is valid UTF-8 reads as UTF-8;
//! the others read in the detected legacy encoding.

use lodestar_metainfo::Info;
use lodestar_store::Preparer;

/// "第一集 高清中文字幕.mkv" in GBK.
const GBK_FILE: &[u8] =
    b"\xb5\xda\xd2\xbb\xbc\xaf \xb8\xdf\xc7\xe5\xd6\xd0\xce\xc4\xd7\xd6\xc4\xbb.mkv";

fn bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(format!("{}:", b.len()).as_bytes());
    out.extend_from_slice(b);
}

/// A v1 info dict named `name`, with one file per path in `files`.
fn info_dict(name: &[u8], files: &[&[u8]]) -> Vec<u8> {
    let mut out = b"d5:filesl".to_vec();
    for f in files {
        out.extend_from_slice(b"d6:lengthi1e4:pathl");
        bytes(&mut out, f);
        out.extend_from_slice(b"ee");
    }
    out.extend_from_slice(b"e4:name");
    bytes(&mut out, name);
    out.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    out.extend_from_slice(&[0; 20]);
    out.push(b'e');
    out
}

#[test]
fn prepared_text_reads_each_field_as_utf8_where_it_is_utf8() {
    let name = "Συλλογή ταινιών";
    let raw = info_dict(name.as_bytes(), &[GBK_FILE, "Ελληνικά.txt".as_bytes()]);
    let info = Info::parse(&raw).unwrap();
    let prepared = Preparer::from_dict(None, 3, false)
        .prepare(&info, Some(&raw))
        .unwrap();
    let files = lodestar_pipeline::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    assert_eq!(prepared.name, name);
    let paths: Vec<String> = files.iter().map(|f| f.path.join("/")).collect();
    assert_eq!(paths, ["第一集 高清中文字幕.mkv", "Ελληνικά.txt"]);
}
