use std::fs;
use std::path::Path;

use fc_core::textfile::rewrite_text;
use tempfile::tempdir;

#[test]
fn rewrite_keeps_utf8_bom_and_crlf() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("a.txt");
    fs::write(&path, b"\xEF\xBB\xBFone\r\ntwo\r\n").unwrap();
    rewrite_text(&path, "one\ntwo\nthree").unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    assert_eq!(text, "one\r\ntwo\r\nthree\r\n");
}

#[test]
fn rewrite_keeps_legacy_encoding() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("gbk.txt");
    let enc = encoding_rs::GBK;
    let (bytes, _, _) = enc.encode("中文\t说明\n");
    fs::write(&path, bytes.as_ref()).unwrap();
    rewrite_text(&path, "中文\n新增").unwrap();
    let saved = fs::read(&path).unwrap();
    let (decoded, _, lossy) = enc.decode(&saved);
    assert!(!lossy);
    assert_eq!(decoded, "中文\n新增\n");
}

#[test]
fn rewrite_creates_new_file_as_utf8_lf() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("new.txt");
    assert!(!Path::new(&path).exists());
    rewrite_text(&path, "hello").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"hello");
}
