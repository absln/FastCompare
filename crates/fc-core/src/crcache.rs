//! CRC32 / SHA-256 校验值缓存 —— 把「读一遍文件」的成本摊销到后面的比较里。
//!
//! 单次比较里算校验值 **不比逐字节比较快**：同样要读完整个文件，而逐字节
//! 比较可以在第一个不同的字节处提前退出。校验值的价值在于**可缓存**：
//!
//! 1. 算过一次的文件把 `(大小, 修改时间) -> 校验值` 记下来，写进
//!    `%APPDATA%\fcmp\crc-cache.json`；
//! 2. 下次比较同一对文件，只要大小和修改时间没变，直接拿缓存里的值判断，
//!    **连文件都不打开**——这才是省下来的那一份 IO；
//! 3. 文件一改，大小或时间变了，旧值自动失效，重新算。
//!
//! 两档强度：CRC32（4 字节，便宜）和 SHA-256（32 字节，敢签字）。

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 缓存文件里最多留多少条：老条目先丢，避免文件无限长。
const MAX_ENTRIES: usize = 50_000;
const CHUNK: usize = 256 * 1024;

/// `路径 -> (大小, 修改时间毫秒, crc32)`。
type Table = HashMap<String, (u64, i64, u32)>;
/// `路径 -> (大小, 修改时间毫秒, sha256 十六进制)`。
type ShaTable = HashMap<String, (u64, i64, String)>;

/// 落盘的样子。`crc` 是 r32 起就有的那张表；`sha` 是 r35 加的，
/// 旧文件没有这一项，`default` 当空表读。
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Tables {
    #[serde(default)]
    crc: Table,
    #[serde(default)]
    sha: ShaTable,
}

#[derive(Default)]
pub struct CrcCache {
    path: Option<PathBuf>,
    table: Table,
    sha: ShaTable,
    /// 这一轮命中的次数（缓存省掉的读取），状态行用。
    hits: usize,
    misses: usize,
}

impl CrcCache {
    /// 只在内存里用（测试、CLI 单次运行）。
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// 读磁盘上的缓存；文件不存在、读不动、格式不对都当成空缓存，不报错。
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let tables = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Tables>(&text).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            table: tables.crc,
            sha: tables.sha,
            hits: 0,
            misses: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.table.len().max(self.sha.len())
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty() && self.sha.is_empty()
    }

    pub fn hits(&self) -> usize {
        self.hits
    }

    pub fn misses(&self) -> usize {
        self.misses
    }

    fn key(path: &Path, size: u64, mtime: i64) -> String {
        format!("{}\u{1}{size}\u{1}{mtime}", path.display())
    }

    /// 大小和修改时间都对得上才算命中。
    pub fn get(&self, path: &Path, size: u64, mtime: i64) -> Option<u32> {
        self.table
            .get(&Self::key(path, size, mtime))
            .map(|entry| entry.2)
    }

    /// 查一次并记账（命中 / 未命中），比较流程走这个。
    pub fn lookup(&mut self, path: &Path, size: u64, mtime: i64) -> Option<u32> {
        let hit = self.get(path, size, mtime);
        if hit.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        hit
    }

    pub fn put(&mut self, path: &Path, size: u64, mtime: i64, crc: u32) {
        self.table
            .insert(Self::key(path, size, mtime), (size, mtime, crc));
    }

    /// SHA-256 的缓存查询（大小 + 修改时间都对得上才算命中）。
    pub fn get_sha(&self, path: &Path, size: u64, mtime: i64) -> Option<&str> {
        self.sha
            .get(&Self::key(path, size, mtime))
            .map(|entry| entry.2.as_str())
    }

    pub fn lookup_sha(&mut self, path: &Path, size: u64, mtime: i64) -> Option<String> {
        let hit = self.get_sha(path, size, mtime).map(str::to_string);
        if hit.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        hit
    }

    pub fn put_sha(&mut self, path: &Path, size: u64, mtime: i64, hex: String) {
        self.sha
            .insert(Self::key(path, size, mtime), (size, mtime, hex));
    }

    /// 写回磁盘。条目超上限时先按「修改时间最新的留着」截断。
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let mut tables = Tables {
            crc: self.table.clone(),
            sha: self.sha.clone(),
        };
        if tables.crc.len() > MAX_ENTRIES {
            let mut rows: Vec<(String, (u64, i64, u32))> = tables.crc.into_iter().collect();
            rows.sort_by_key(|(_, (_, mtime, _))| std::cmp::Reverse(*mtime));
            rows.truncate(MAX_ENTRIES);
            tables.crc = rows.into_iter().collect();
        }
        if tables.sha.len() > MAX_ENTRIES {
            let mut rows: Vec<(String, (u64, i64, String))> = tables.sha.into_iter().collect();
            rows.sort_by_key(|(_, (_, mtime, _))| std::cmp::Reverse(*mtime));
            rows.truncate(MAX_ENTRIES);
            tables.sha = rows.into_iter().collect();
        }
        let text = serde_json::to_string(&tables)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        fs::write(path, text)
    }
}

/// 算一个文件的 CRC32：顺序读大块，中途可以掐断。
pub fn file_crc(path: &Path, cancel: &AtomicBool) -> io::Result<u32> {
    let mut file = fs::File::open(path)?;
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "比较已取消"));
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// 算一个文件的 SHA-256：顺序读大块，中途可以掐断，返回小写十六进制。
pub fn file_sha256(path: &Path, cancel: &AtomicBool) -> io::Result<String> {
    use sha2::{Digest, Sha256};

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "比较已取消"));
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, bytes: &[u8]) {
        let mut file = fs::File::create(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    #[test]
    fn crc_matches_known_value() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        write(&file, b"123456789");
        let cancel = AtomicBool::new(false);
        // CRC-32/ISO-HDLC 的标准校验值。
        assert_eq!(file_crc(&file, &cancel).unwrap(), 0xCBF4_3926);
    }

    #[test]
    fn cache_roundtrip_and_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("crc-cache.json");
        let file = dir.path().join("a.txt");
        write(&file, b"hello");

        let mut cache = CrcCache::load(&store);
        let crc = file_crc(&file, &AtomicBool::new(false)).unwrap();
        cache.put(&file, 5, 1_000, crc);
        cache.save().unwrap();

        let mut again = CrcCache::load(&store);
        assert_eq!(again.lookup(&file, 5, 1_000), Some(crc));
        assert_eq!(again.hits(), 1);
        // 大小或时间一变，缓存就不认了。
        assert_eq!(again.lookup(&file, 6, 1_000), None);
        assert_eq!(again.lookup(&file, 5, 1_001), None);
        assert_eq!(again.misses(), 2);
    }

    #[test]
    fn sha_matches_known_value() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        write(&file, b"123456789");
        // SHA-256("123456789") 的标准摘要。
        assert_eq!(
            file_sha256(&file, &AtomicBool::new(false)).unwrap(),
            "15e2b0d3c33891ebb0f1ef609ec419420c20e320ce94c65fbc8c3312448eb225"
        );
    }

    #[test]
    fn sha_cache_rounds_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("crc-cache.json");
        let file = dir.path().join("a.txt");
        write(&file, b"hello");

        let mut cache = CrcCache::load(&store);
        let hex = file_sha256(&file, &AtomicBool::new(false)).unwrap();
        cache.put_sha(&file, 5, 7, hex.clone());
        // 同一份文件里 CRC 与 SHA 两张表互不干扰。
        cache.put(&file, 5, 7, 0xCB1D_1F5A);
        cache.save().unwrap();

        let mut again = CrcCache::load(&store);
        assert_eq!(again.lookup_sha(&file, 5, 7), Some(hex));
        assert_eq!(again.get(&file, 5, 7), Some(0xCB1D_1F5A));
        assert_eq!(again.lookup_sha(&file, 5, 8), None);
    }

    #[test]
    fn save_truncates_to_limit() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("crc-cache.json");
        let mut cache = CrcCache::load(&store);
        for ix in 0..(MAX_ENTRIES + 10) {
            cache.put(Path::new(&format!("p{ix}")), 1, ix as i64, ix as u32);
        }
        cache.save().unwrap();
        let reloaded = CrcCache::load(&store);
        assert_eq!(reloaded.len(), MAX_ENTRIES);
    }
}
