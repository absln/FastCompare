//! 检查更新与自替换安装（对着 GitHub Releases 的静态清单 `latest.json`）。
//!
//! 走 `self_update` 的 **manifest** 后端：清单里列着每个平台那一个压缩包的下载地址与
//! sha256，比 GitHub 的 REST API 省事——不占每小时 60 次的匿名配额，也就不会因为反复
//! 检查被限流。`latest.json` 由 `.github/workflows/release.yml` 在打 tag 时生成，和
//! 压缩包一起挂在同一个 release 下，地址固定为
//! `https://github.com/<owner>/<repo>/releases/latest/download/latest.json`。
//!
//! 清单里没有 `latest.json` 的老版本（或仓库里还没发过 release）会回落到 GitHub 的
//! REST API；两条都失败才报错。检查只读清单，安装才会下载压缩包、校验 sha256、把
//! 正在跑的 exe 就地换掉，然后由 [`relaunch`] 起一个新进程接管。
//!
//! 资产名里必须带 [`PLATFORM`]（发布流水线切成 `FastCompare-<版本>-windows-x64.zip`），
//! `self_update` 靠这个子串挑包。

use std::time::Duration;

use crate::i18n::{tr, trf};

/// 检查更新用的仓库。发布流水线（`.github/workflows/release.yml`）必须和这里一致。
pub const REPO_OWNER: &str = "absln";
pub const REPO_NAME: &str = "FastCompare";

/// 静态清单地址（`releases/latest/download/...` 是一次重定向，不是 REST API）。
pub const MANIFEST_URL: &str =
    "https://github.com/absln/FastCompare/releases/latest/download/latest.json";

/// CNB 镜像的清单：`cnb.cool/absln/fastcompare` 的 `latest` release 里那份。
/// 这份清单由 `Sync to CNB` 作业现产（资产地址指回 cnb.cool），走腾讯云 CDN，
/// 国内基本不超时，所以排在 [`MANIFEST_URLS`] 的最前面。
pub const CNB_MANIFEST_URL: &str =
    "https://cnb.cool/absln/fastcompare/-/releases/latest/download/latest.json";

/// 依次尝试的清单：先 CNB，最后 GitHub。两份清单各自带着同一个域上的下载地址
/// （`latest.json` 用 github.com、CNB 那份用 cnb.cool），所以命中哪条就在哪条上继续下载。
///
/// 曾经还有一条 Gitee 兜底（`latest-gitee.json`）：国内那个镜像仓一直没建起来，
/// 每次 `auto` 都白跑一趟 404，2026-12 起连同按钮、清单、发布步骤一起删掉了。
pub const MANIFEST_URLS: [&str; 2] = [CNB_MANIFEST_URL, MANIFEST_URL];

/// 用户在设置里选的源：`auto` / `cnb` / `github`。
///
/// 只管**顺序**，不管「只用哪个」——选中的源连不上时，后面的源仍然会兜底，
/// 否则用户在这个网络里给自己点了死路。
static SOURCE_PREF: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn set_source_pref(value: &str) {
    let value = match value {
        "github" => "github",
        "cnb" => "cnb",
        // 老配置里可能还留着 `gitee`：那条源已经没有了，当「自动」处理。
        _ => "auto",
    };
    if let Ok(mut slot) = SOURCE_PREF.lock() {
        *slot = value.to_string();
    }
}

pub fn source_pref() -> String {
    match SOURCE_PREF.lock() {
        Ok(slot) if !slot.is_empty() => slot.clone(),
        _ => "auto".to_string(),
    }
}

/// 这次要按什么顺序试：选中的源排第一，另一条跟着兜底。
pub fn manifest_urls() -> [&'static str; 2] {
    match source_pref().as_str() {
        "github" => [MANIFEST_URL, CNB_MANIFEST_URL],
        // `auto` 与 `cnb`：CNB 是离得最近的那条
        _ => MANIFEST_URLS,
    }
}

/// 压缩包里可执行文件的名字（`self_update` 用它在包里找文件，Windows 会补 `.exe`）。
const BIN_NAME: &str = "FastCompare";

/// 这次构建的版本号，拿它和清单里的版本比。发布 tag 必须与 `Cargo.toml` 一致，
/// 否则装上去的版本号和程序自己报的对不上，下次检查又会「发现更新」。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 本机要下载哪个包：名字里带这个子串的资产就是它。
/// 发布流水线按同样的六个串出包（`-Platform windows-x64` 这种），两边必须一致。
pub const PLATFORM: &str = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    "windows-x64"
} else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
    "windows-arm64"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "linux-x64"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "linux-arm64"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "macos-x64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64"
} else {
    // 其余架构（riscv 之类）不发布：给一个不会命中任何资产的名字，检查更新时就报「没有这个平台的包」
    "unsupported"
};

/// 一条源最多等多久：到点就判这条失败，接着试下一条。
///
/// 光靠 HTTP 库自己的 timeout 不够：DNS 卡住、TCP 握手被丢包时 connect 迟迟不返回，
/// 整条链路就会停在第一条源上（实测 github.com 直连能卡到十几秒以上）。所以每个源都
/// 丢进子线程跑，主线程拿 [`with_deadline`] 的看门狗守着，到点直接换下一条。
const TIMEOUT: Duration = Duration::from_secs(15);

/// 在 `budget` 内等 `job` 的结果；到点就放弃它（那条请求线程会被丢下自生自灭，
/// 进程退出时一起收掉——总共只有几条，不会攒起来）。
fn with_deadline<T, F>(budget: Duration, job: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(job());
    });
    match rx.recv_timeout(budget) {
        Ok(value) => Ok(value),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(trf(format!("{} 秒没有响应", budget.as_secs())))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(tr("请求线程意外退出")),
    }
}

/// 检查 / 安装的状态，主页那一行按它换文案和按钮。
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub enum Status {
    /// 还没查过（或者静默检查失败后回到了这里）。
    #[default]
    Idle,
    Checking,
    /// 已经是最新。
    UpToDate,
    /// 有新版本，里面是它的版本号。
    Available(String),
    Downloading,
    /// 已经装好，进程正要重启到新版本。
    Installed(String),
    /// 出错信息，主页原样显示。
    Failed(String),
}

impl Status {
    /// 有新版本等着装。
    pub fn is_available(&self) -> bool {
        matches!(self, Status::Available(_))
    }

    /// 正在查 / 正在装：这时再点按钮不再发第二次请求。
    pub fn is_busy(&self) -> bool {
        matches!(self, Status::Checking | Status::Downloading)
    }
}

/// 主页要画的那点状态。
#[derive(Clone, Default)]
pub struct State {
    pub status: Status,
    /// 下载进度百分比（服务器没给 `Content-Length` 时是 `None`）。
    pub percent: Option<u32>,
    /// 已经下到的字节数 / 总字节数（总长未知时是 0）。「关于」页把它拼成
    /// 「4.0 MB / 9.8 MB（41%）」，比只有一个百分比好判断卡在哪儿。
    pub downloaded: u64,
    pub total: u64,
    /// 「关于」页要显示的更新日志正文（不含版本标题行）。启动时是本版本自带的那段，
    /// 查到新版本后换成新版本的那段。
    pub notes: Option<String>,
    /// 每次检查 +1：跑完发现过程中又发起过一次，就把这次的结果丢掉（只认最新的）。
    pub serial: u64,
}

/// 查最新版本：比当前新就返回它的版本号，否则 `None`。
///
/// 阻塞式，调用方把它丢到后台线程 / 后台执行器上跑。
pub fn check() -> Result<Option<String>, String> {
    check_inner()
}

fn check_inner() -> Result<Option<String>, String> {
    // 逐个源试；只要有一个源给出了结论（有新版本 / 已是最新）就停下。
    // 全挂的时候把每个源的错因都拼出来，用户能看出是「CNB 404」还是「GitHub 超时」。
    // 每条都带硬性截止时间：一条卡住不能拖死整条链路。
    let budget = TIMEOUT + Duration::from_secs(2);
    let mut errors: Vec<String> = Vec::new();
    // 镜像停在旧版本不算错，但也不能当成「已是最新」——那会让更新被悄悄藏起来。
    let mut stale: Vec<String> = Vec::new();
    for url in manifest_urls() {
        let this = url.to_string();
        match with_deadline(budget, move || check_manifest(&this)) {
            Ok(Ok(version)) => match judge(&version) {
                Verdict::Newer => return Ok(Some(version)),
                Verdict::Same => return Ok(None),
                Verdict::Stale => stale.push(format!("停在 {version}（{url}）")),
            },
            Ok(Err(error)) => errors.push(format!("{error}（{url}）")),
            Err(slow) => errors.push(format!("{slow}（{url}）")),
        }
    }
    // 三份清单都读不到，最后再问一次 GitHub 的 REST API：老仓库（还没产清单）只有这条路。
    match with_deadline(budget, check_github_api) {
        Ok(Ok(version)) => match judge(&version) {
            Verdict::Newer => Ok(Some(version)),
            Verdict::Same => Ok(None),
            Verdict::Stale => {
                stale.push(format!("停在 {version}（GitHub API）"));
                Ok(None)
            }
        },
        // 一条源都没通，但已知都只是「镜像落后」时，按「已是最新」处理更接近事实。
        Ok(Err(_)) if errors.is_empty() && !stale.is_empty() => Ok(None),
        Ok(Err(api_error)) => Err(format!(
            "清单源：{}；GitHub API：{api_error}",
            errors.join("；")
        )),
        Err(_) if errors.is_empty() && !stale.is_empty() => Ok(None),
        Err(slow) => Err(format!("清单源：{}；GitHub API：{slow}", errors.join("；"))),
    }
}

/// 清单里的版本与当前版本比下来是什么关系。
enum Verdict {
    /// 清单里的更新。
    Newer,
    /// 就是当前这一版。
    Same,
    /// 比当前还旧：镜像 / 清单还没同步上来，不能拿它下结论。
    Stale,
}

fn judge(version: &str) -> Verdict {
    match compare_versions(version, APP_VERSION) {
        std::cmp::Ordering::Greater => Verdict::Newer,
        std::cmp::Ordering::Equal => Verdict::Same,
        std::cmp::Ordering::Less => Verdict::Stale,
    }
}

/// 比 `a` 与 `b` 两个版本号（点分数字，`1.2.3`；后缀如 `-rc1` 只按字符串比）。
///
/// 不引第三方 crate：发布版本永远是自己按 `MAJOR.MINOR.PATCH` 写的。
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn core(version: &str) -> Vec<u64> {
        version
            .split('-')
            .next()
            .unwrap_or("")
            .split('.')
            .map(|part| part.trim().parse::<u64>().unwrap_or(0))
            .collect()
    }
    let (left, right) = (core(a), core(b));
    let len = left.len().max(right.len());
    for index in 0..len {
        let pick = |v: &Vec<u64>| v.get(index).copied().unwrap_or(0);
        match pick(&left).cmp(&pick(&right)) {
            std::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// 一条静态清单：返回清单里写的版本号（不管比不比当前新）。
///
/// 比不比当前新交给 [`judge`]——清单版本比当前**旧**时说明镜像还没同步，
/// 这种源不能给出「已是最新」的结论，要接着问下一条。
fn check_manifest(manifest_url: &str) -> Result<String, String> {
    let updater = self_update::backends::manifest::Update::configure()
        .manifest_url(manifest_url)
        .bin_name(BIN_NAME)
        .target(PLATFORM)
        .current_version(APP_VERSION)
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let releases = updater
        .get_latest_release()
        .map_err(|error| error.to_string())?;
    releases
        .latest()
        .map(|release| release.version().to_string())
        .ok_or_else(|| "清单里没有版本".to_string())
}

/// 没有清单时的回落：GitHub 的 REST API（匿名约 60 次/小时，只留给还没有清单的仓库）。
fn check_github_api() -> Result<String, String> {
    let updater = self_update::backends::github::Update::configure()
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name(BIN_NAME)
        .target(PLATFORM)
        .current_version(APP_VERSION)
        .build()
        .map_err(|error| error.to_string())?;
    let releases = updater
        .get_latest_release()
        .map_err(|error| error.to_string())?;
    releases
        .latest()
        .map(|release| release.version().to_string())
        .ok_or_else(|| "GitHub API 没有版本".to_string())
}

/// 下载并安装最新版本，返回装上的版本号。
///
/// `progress` 每读到一块就回调一次 `(已下载字节, 总字节)`；总长未知时第二项是 `None`。
/// 装完 exe 已经被替换，调用方接着调 [`relaunch`]。
pub fn install(
    progress: std::sync::Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
) -> Result<String, String> {
    // 两个源挨个试：某个源的包下不下来（被墙、资产没传完）就换另一个，而不是直接报错。
    let mut errors: Vec<String> = Vec::new();
    for manifest_url in manifest_urls() {
        let mut builder = self_update::backends::manifest::Update::configure();
        builder
            .manifest_url(manifest_url)
            .bin_name(BIN_NAME)
            .target(PLATFORM)
            .current_version(APP_VERSION)
            // 清单里有 sha256：下载被截断或换了包会在这儿失败，而不是装上去再崩。
            .verify_release_digest(true)
            // GUI 进程：不许往 stdio 打东西，也不许等 stdin。
            .no_confirm(true)
            .show_output(false)
            .show_download_progress(false)
            .progress_callback({
                let progress = progress.clone();
                move |downloaded, total| progress(downloaded, total)
            });
        let updater = match builder.build() {
            Ok(updater) => updater,
            Err(error) => {
                errors.push(format!("{error}（{manifest_url}）"));
                continue;
            }
        };
        match updater.update() {
            Ok(status) => return Ok(status.version().to_string()),
            Err(error) => errors.push(format!("{error}（{manifest_url}）")),
        }
    }
    Err(format!("所有源都装不上：{}", errors.join("；")))
}

/// 起一个新进程接管，然后退出自己。
///
/// `FCMP_RESTARTED` 让单实例检查放行：新进程启动时老进程可能还没退干净。
pub fn relaunch() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .env("FCMP_RESTARTED", "1")
            .spawn();
    }
    std::process::exit(0);
}

/// 下载进度换算成百分比：服务器给了正的总长才算得出来。
pub fn percent_of(downloaded: u64, total: Option<u64>) -> Option<u32> {
    match total {
        Some(total) if total > 0 => {
            Some(((downloaded.min(total) as f64 / total as f64) * 100.0).round() as u32)
        }
        _ => None,
    }
}

/// 字节数换成人读的大小：`4.0 MB`、`912 B`。
///
/// 按 1024 进制、只留一位小数——进度那一行要能一眼扫过去，不是让人做除法。
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let size = bytes as f64;
    if size < KB {
        format!("{bytes} B")
    } else if size < MB {
        format!("{:.1} KB", size / KB)
    } else if size < GB {
        format!("{:.1} MB", size / MB)
    } else {
        format!("{:.2} GB", size / GB)
    }
}

/// 更新日志的文件名：仓库默认分支根上的那份 markdown。
const CHANGELOG_FILE: &str = "CHANGELOG_zh.md";

/// 读更新日志的两条地址，顺序跟 [`manifest_urls`] 一致：选中的源排第一，另一条兜底。
///
/// 都是「直接读仓库里的文件」，不需要为日志多发一份 release 资产；分支写死 `master`，
/// 与 `release.yml` 提交清单的那个分支一致。
fn changelog_urls() -> [String; 2] {
    let github = format!(
        "https://raw.githubusercontent.com/{REPO_OWNER}/{REPO_NAME}/master/{CHANGELOG_FILE}"
    );
    let cnb = format!("https://cnb.cool/absln/fastcompare/-/git/raw/master/{CHANGELOG_FILE}");
    match source_pref().as_str() {
        "github" => [github, cnb],
        _ => [cnb, github],
    }
}

/// 读一份纯文本文件；拿不到就给 `None`（日志读不到不该在界面上报错）。
///
/// 复用 `self_update` 自带的下载器，不再多引一个 HTTP 库。
fn fetch_text(url: &str) -> Option<String> {
    let mut bytes: Vec<u8> = Vec::new();
    self_update::Download::from_url(url)
        .timeout(TIMEOUT)
        .download_to(&mut bytes)
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// 从整份更新日志里切出 `## [版本] …` 那一段（含标题行，方便界面把它画成小标题）。
///
/// 段落止于下一个 `## [` 标题；文件里没有这个版本就给 `None`——镜像没同步上来时
/// 不该把别的版本的日志当成这一版的。
fn section_of(text: &str, version: &str) -> Option<String> {
    let head = format!("## [{version}]");
    let mut body: Vec<&str> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("## [") {
            if inside {
                break;
            }
            // `## [0.1.1]` 不能吃掉 `## [0.1.13]`：标题后面必须紧跟空格或直接行尾
            inside = match line.strip_prefix(&head) {
                Some(rest) => rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()),
                None => false,
            };
            if inside {
                body.push(line);
            }
            continue;
        }
        if inside {
            body.push(line);
        }
    }
    let body = body.join("\n").trim().to_string();
    (!body.is_empty()).then_some(body)
}

/// 本版本自带的更新日志：编译期把仓库里那份打进来，离线也看得到。
pub fn local_notes() -> Option<String> {
    section_of(include_str!("../../../CHANGELOG_zh.md"), APP_VERSION)
}

/// 某个版本的更新日志正文：先问源上的最新文件，读不到就用本版本自带的那份。
///
/// 只在「查到新版本」时按新版本号调用；源里还没有这一版（镜像落后）就退回本版本的，
/// 界面上宁可显示旧日志，也不留一块空白。
pub fn notes(version: &str) -> Option<String> {
    for url in changelog_urls() {
        let want = version.to_string();
        if let Ok(Some(section)) = with_deadline(TIMEOUT + Duration::from_secs(2), move || {
            fetch_text(&url).and_then(|text| section_of(&text, &want))
        }) {
            return Some(section);
        }
    }
    local_notes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_needs_a_known_total() {
        assert_eq!(percent_of(0, Some(200)), Some(0));
        assert_eq!(percent_of(50, Some(200)), Some(25));
        assert_eq!(percent_of(200, Some(200)), Some(100));
        // 超了（有的 CDN 报的总长偏小）就按 100% 算，别显示 123%。
        assert_eq!(percent_of(300, Some(200)), Some(100));
        assert_eq!(percent_of(10, None), None);
        assert_eq!(percent_of(10, Some(0)), None);
    }

    #[test]
    fn asset_names_carry_the_platform_tag() {
        // 发布流水线切出来的名字必须能被子串匹配到，否则 self_update 找不到包。
        let asset = format!("FastCompare-{APP_VERSION}-{PLATFORM}.zip");
        assert!(asset.contains(PLATFORM));
        // 六个平台串必须和 release.yml 的 matrix 一一对应
        assert!(
            matches!(
                PLATFORM,
                "windows-x64"
                    | "windows-arm64"
                    | "linux-x64"
                    | "linux-arm64"
                    | "macos-x64"
                    | "macos-arm64"
            ),
            "PLATFORM={PLATFORM}"
        );
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(PLATFORM, "windows-x64");
    }

    #[test]
    fn status_tells_busy_and_available_apart() {
        assert!(Status::Checking.is_busy());
        assert!(Status::Downloading.is_busy());
        assert!(!Status::Idle.is_busy());
        assert!(Status::Available("1.2.3".into()).is_available());
        assert!(!Status::UpToDate.is_available());
        assert!(!Status::Installed("1.2.3".into()).is_available());
    }

    /// 偏好只改顺序：两条源始终都在，没选中的排在后面兜底。
    #[test]
    fn source_pref_only_reorders() {
        set_source_pref("auto");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
        assert_eq!(manifest_urls()[1], MANIFEST_URL);
        set_source_pref("cnb");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
        set_source_pref("github");
        assert_eq!(manifest_urls()[0], MANIFEST_URL);
        assert_eq!(manifest_urls()[1], CNB_MANIFEST_URL);
        // 乱填的（含已经删掉的 `gitee`）当 auto，别把用户手改的坏值带进网络层
        set_source_pref("gitee");
        assert_eq!(source_pref(), "auto");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
        set_source_pref("ftp");
        assert_eq!(source_pref(), "auto");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
    }

    /// 手动跑一次真网络（`cargo test -p fcmp-gpui live_check -- --ignored --nocapture`）。
    #[test]
    #[ignore]
    fn live_check() {
        let t = std::time::Instant::now();
        let out = check();
        println!("live_check {:?} in {:?}", out, t.elapsed());
    }

    /// 字节数按 1024 进制换算，只留一位小数：进度行不该让人做除法。
    #[test]
    fn bytes_are_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(912), "912 B");
        assert_eq!(format_bytes(4 * 1024), "4.0 KB");
        assert_eq!(format_bytes(4_194_304), "4.0 MB");
        assert_eq!(format_bytes(10_276_045), "9.8 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    /// 日志按版本切段：`## [0.1.1]` 不能吃掉 `## [0.1.13]`，段落止于下一个标题。
    #[test]
    fn changelog_section_is_cut_by_version() {
        let text = "# 更新日志\n\n## [0.1.13] 2026-12-25\n\n**新增**\n- 甲\n\n## [0.1.1] 2026-12-01\n\n- 乙\n";
        let section = section_of(text, "0.1.13").expect("0.1.13 该有");
        assert!(section.starts_with("## [0.1.13] 2026-12-25"));
        assert!(section.contains("- 甲"));
        assert!(!section.contains("乙"), "不能把下一个版本的段落带进来");
        // 前缀相同但版本不同的标题不算命中
        assert!(section_of(text, "0.1.1").unwrap().contains("乙"));
        assert!(section_of(text, "0.1.2").is_none());
        // 仓库里那份必须有当前版本的一段，否则「关于」页永远看不到日志
        assert!(
            local_notes().is_some(),
            "CHANGELOG_zh.md 里缺 {APP_VERSION} 的段落"
        );
    }

    /// 版本比较：镜像停在旧版本时不能当「已是最新」，否则更新会被悄悄藏起来。
    #[test]
    fn stale_manifest_is_not_up_to_date() {
        use std::cmp::Ordering;
        assert_eq!(compare_versions("0.1.8", "0.1.8"), Ordering::Equal);
        assert_eq!(compare_versions("0.1.10", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.2", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.1.6", "0.1.8"), Ordering::Less);
        assert_eq!(compare_versions("1.0.0-rc1", "1.0.0"), Ordering::Equal);
        assert!(matches!(judge("0.1.6"), Verdict::Stale));
        assert!(matches!(judge(APP_VERSION), Verdict::Same));
        assert!(matches!(judge("9.9.9"), Verdict::Newer));
    }

    /// 看门狗：快任务原样拿到结果，慢任务到点被放弃（不能把整条链路拖死）。
    #[test]
    fn deadline_gives_up_on_a_hung_source() {
        let quick = with_deadline(Duration::from_secs(5), || 7u8);
        assert_eq!(quick.unwrap(), 7);

        let started = std::time::Instant::now();
        let slow = with_deadline(Duration::from_millis(60), || {
            std::thread::sleep(Duration::from_secs(2));
            "never"
        });
        assert!(slow.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));

        let panicked = with_deadline(Duration::from_secs(5), || {
            let _: u8 = "x".parse().unwrap();
        });
        assert!(panicked.is_err());
    }
}
