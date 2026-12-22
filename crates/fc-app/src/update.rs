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

/// Gitee 镜像的清单：`gitee.com/absln/fastcompare` 的默认分支根上那份。
pub const GITEE_MANIFEST_URL: &str =
    "https://gitee.com/absln/fastcompare/raw/master/latest-gitee.json";

/// CNB 镜像的清单：`cnb.cool/absln/fastcompare` 的 `latest` release 里那份。
/// 这份清单由 `Sync to CNB` 作业现产（资产地址指回 cnb.cool），走腾讯云 CDN，
/// 国内基本不超时，所以排在 [`MANIFEST_URLS`] 的最前面。
pub const CNB_MANIFEST_URL: &str =
    "https://cnb.cool/absln/fastcompare/-/releases/latest/download/latest.json";

/// 依次尝试的清单：先 CNB，再 Gitee，最后 GitHub。三份清单各自带着同一个域上的
/// 下载地址（`latest.json` 用 github.com、`latest-gitee.json` 用 gitee.com、CNB 那份用
/// cnb.cool），所以命中哪条就在哪条上继续下载，不用再换域重试。
pub const MANIFEST_URLS: [&str; 3] = [CNB_MANIFEST_URL, GITEE_MANIFEST_URL, MANIFEST_URL];

/// 用户在设置里选的源：`auto` / `cnb` / `gitee` / `github`。
///
/// 只管**顺序**，不管「只用哪个」——选中的源连不上时，后面的源仍然会兜底，
/// 否则用户在这个网络里给自己点了死路。
static SOURCE_PREF: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn set_source_pref(value: &str) {
    let value = match value {
        "github" => "github",
        "gitee" => "gitee",
        "cnb" => "cnb",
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

/// 这次要按什么顺序试：选中的源排第一，其余按「国内可达性」跟着兜底。
pub fn manifest_urls() -> [&'static str; 3] {
    match source_pref().as_str() {
        "github" => [MANIFEST_URL, CNB_MANIFEST_URL, GITEE_MANIFEST_URL],
        "gitee" => [GITEE_MANIFEST_URL, CNB_MANIFEST_URL, MANIFEST_URL],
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
/// 发布流水线按同样的四个串出包（`-Platform windows-x64` 这种），两边必须一致。
pub const PLATFORM: &str = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    "windows-x64"
} else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
    "windows-arm64"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "linux-x64"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "linux-arm64"
} else {
    // macOS 等暂不发布：给一个不会命中任何资产的名字，检查更新时就报「没有这个平台的包」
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
    // 全挂的时候把每个源的错因都拼出来，用户能看出是「Gitee 404」还是「GitHub 超时」。
    // 每条都带硬性截止时间：一条卡住不能拖死整条链路。
    let budget = TIMEOUT + Duration::from_secs(2);
    let mut errors: Vec<String> = Vec::new();
    for url in manifest_urls() {
        let this = url.to_string();
        let outcome = with_deadline(budget, move || check_manifest(&this));
        match outcome {
            Ok(Ok(found)) => return Ok(found),
            Ok(Err(error)) => errors.push(format!("{error}（{url}）")),
            Err(slow) => errors.push(format!("{slow}（{url}）")),
        }
    }
    // 三份清单都读不到，最后再问一次 GitHub 的 REST API：老仓库（还没产清单）只有这条路。
    match with_deadline(budget, check_github_api) {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(api_error)) => Err(format!(
            "清单源：{}；GitHub API：{api_error}",
            errors.join("；")
        )),
        Err(slow) => Err(format!("清单源：{}；GitHub API：{slow}", errors.join("；"))),
    }
}

/// 一条静态清单：有更新的版本就返回它的版本号。
fn check_manifest(manifest_url: &str) -> Result<Option<String>, String> {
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
    if !releases
        .is_update_available()
        .map_err(|error| error.to_string())?
    {
        return Ok(None);
    }
    releases
        .latest()
        .map(|release| Some(release.version().to_string()))
        .ok_or_else(|| "清单里没有比当前更新的版本".to_string())
}

/// 没有清单时的回落：GitHub 的 REST API（匿名约 60 次/小时，只留给还没有清单的仓库）。
fn check_github_api() -> Result<Option<String>, String> {
    let updater = self_update::backends::github::Update::configure()
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name(BIN_NAME)
        .target(PLATFORM)
        .current_version(APP_VERSION)
        .build()
        .map_err(|error| error.to_string())?;
    updater
        .is_update_available()
        .map(|release| release.map(|release| release.version().to_string()))
        .map_err(|error| error.to_string())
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
        // 四个平台串必须和 release.yml 的 matrix 一一对应
        assert!(
            matches!(
                PLATFORM,
                "windows-x64" | "windows-arm64" | "linux-x64" | "linux-arm64"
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

    /// 偏好只改顺序：三个源始终都在，没选中的排在后面兜底。
    #[test]
    fn source_pref_only_reorders() {
        set_source_pref("auto");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
        assert_eq!(manifest_urls()[1], GITEE_MANIFEST_URL);
        set_source_pref("cnb");
        assert_eq!(manifest_urls()[0], CNB_MANIFEST_URL);
        set_source_pref("github");
        assert_eq!(manifest_urls()[0], MANIFEST_URL);
        assert_eq!(manifest_urls()[1], CNB_MANIFEST_URL);
        set_source_pref("gitee");
        assert_eq!(manifest_urls()[0], GITEE_MANIFEST_URL);
        assert_eq!(manifest_urls()[1], CNB_MANIFEST_URL);
        // 乱填的当 auto，别把用户手改的坏值带进网络层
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
