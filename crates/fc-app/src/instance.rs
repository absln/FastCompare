//! 单实例 + 路径队列：**全程只有一个进程**，新的比较都以标签页的形式开。
//!
//! 本机固定端口 [`PORT`] 由先起来的那个窗口占住。第二个 `fcmp-gpui` 起来时：
//! 连得上（并且对端先报 `fcmp` 这三个字节）就把命令行里的路径递给它、自己退出；
//! 连不上（那是别的程序占着端口，或者根本没有实例）就照常开窗。
//!
//! 窗口收到路径后走 `open_pair`：当前标签是空白页就地用掉，否则新开一个标签——
//! 于是「再点一次 exe / 资源管理器里再比一对」都只是多一个标签，不会多一个进程。
//!
//! 什么路径都没带（双击 exe、开始菜单）时发一句 `focus`：已有窗口直接激活到前台。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// 本机只允许一个窗口占这个端口。
pub const PORT: u16 = 47813;

/// 对端是不是 fcmp：先互报一句，避免把别人的端口当成自己人。
const HELLO: &[u8; 4] = b"fcmp";

/// 资源管理器有两个动词：`--left` 埋下左侧那一项，`--with` 把它和点中的这一项配对。
/// 不带动词的路径先排队，等到第二项再比。
pub fn launch_lines(raw: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut action = "";
    for arg in raw {
        match arg.as_str() {
            "--left" => {
                action = "left";
                continue;
            }
            "--with" => {
                action = "with";
                continue;
            }
            other if other.starts_with("--") => continue,
            _ => {}
        }
        if action.is_empty() {
            lines.push(arg.clone());
        } else {
            // Windows 文件名里不可能有制表符，拿它当动词与路径的分隔符。
            lines.push(format!("{action}\t{arg}"));
        }
        action = "";
    }
    lines
}

fn addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], PORT))
}

/// 把路径交给已经在跑的那个窗口。返回 `true` 表示本机确实已有实例（调用方该退出）。
/// 不带路径也返回 `true`——那只是把已有窗口叫到前台。
pub fn forward(lines: &[String]) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr(), Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    // 握手：对面先报 `fcmp`，确认是我们自己的窗口而不是别的程序占着端口。
    let mut hello = [0u8; 4];
    if stream.read_exact(&mut hello).is_err() || &hello != HELLO {
        return false;
    }
    let payload = if lines.is_empty() {
        "focus\n".to_string()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    let _ = stream.write_all(payload.as_bytes());
    let _ = stream.flush();
    true
}

/// 占住固定端口，返回一条「又来了一批路径」的通道。
/// 端口占不到说明本机上已经有一个窗口在跑（它先占了），这里返回 `None`。
pub fn listen() -> Option<Receiver<Vec<String>>> {
    let listener = TcpListener::bind(addr()).ok()?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
            if stream.write_all(HELLO).is_err() {
                continue;
            }
            let mut text = String::new();
            // 对方写完就关，读到 EOF 为止（调用方一般会主动 shutdown）。
            let _ = stream.read_to_string(&mut text);
            let lines: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            if !lines.is_empty() && tx.send(lines).is_err() {
                // 窗口已经关了，这个线程也可以歇了。
                break;
            }
        }
    });
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbs_become_tagged_lines() {
        let raw: Vec<String> = ["--left", r"C:\a", "--with", r"C:\b"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            launch_lines(&raw),
            vec!["left\tC:\\a".to_string(), "with\tC:\\b".to_string()]
        );
    }

    #[test]
    fn bare_paths_stay_bare() {
        let raw: Vec<String> = [r"C:\a", r"C:\b"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            launch_lines(&raw),
            vec!["C:\\a".to_string(), "C:\\b".to_string()]
        );
    }

    #[test]
    fn a_single_path_queues_alone() {
        let raw: Vec<String> = [r"C:\only"].iter().map(|s| s.to_string()).collect();
        assert_eq!(launch_lines(&raw), vec!["C:\\only".to_string()]);
    }

    /// 一个进程独占端口：第二个 `listen` 必须失败，它只能 `forward` 给第一个。
    #[test]
    fn one_instance_owns_the_port() {
        let rx = listen().expect("first listener takes the port");
        assert!(listen().is_none(), "第二个实例占不到端口");

        assert!(forward(&["x\ty".to_string(), "z".to_string()]));
        let got = rx.recv_timeout(Duration::from_secs(2)).expect("delivered");
        assert_eq!(got, vec!["x\ty".to_string(), "z".to_string()]);

        // 不带路径：只把已有窗口叫到前台。
        assert!(forward(&[]));
        let got = rx.recv_timeout(Duration::from_secs(2)).expect("focus");
        assert_eq!(got, vec!["focus".to_string()]);
    }
}
