//! 单实例 + 路径队列。
//!
//! 第二个 `fcmp-gpui` 起来时，如果已经有一个窗口在跑，就把命令行里的路径通过本机
//! 端口交给它，自己直接退出——资源管理器里连点多下只留一个窗口。
//! 端口写在 `%TEMP%\fcmp-gpui.port`，谁先起来谁占。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// 端口号存在这里，后起的实例读它。
fn port_file() -> PathBuf {
    std::env::temp_dir().join("fcmp-gpui.port")
}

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

/// 把路径交给已经在跑的那个窗口；没有实例在跑（端口文件过期、连不上）就返回 false。
pub fn forward(lines: &[String]) -> bool {
    if lines.is_empty() {
        return false;
    }
    let Some(port) = std::fs::read_to_string(port_file())
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
    else {
        return false;
    };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else {
        return false;
    };
    // 对端读完就关，写一小段就够。
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let payload = format!("{}\n", lines.join("\n"));
    stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
}

/// 占住端口，返回一条「又来了一批路径」的通道。
/// 端口占不住说明本机上已经有一个窗口在跑（它先占了），这里返回 `None`，
/// 由调用方照常开窗——多开一个窗口总比什么都不开好。
pub fn listen() -> Option<Receiver<Vec<String>>> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let _ = std::fs::write(port_file(), port.to_string());

    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
            let mut text = String::new();
            // 对方写完就关，读到 EOF 为止。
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

    #[test]
    fn empty_arguments_are_not_forwarded() {
        assert!(!forward(&[]));
    }

    #[test]
    fn a_listener_hands_paths_over_the_port() {
        let rx = listen().expect("bind a port");
        assert!(forward(&["x\ty".to_string(), "z".to_string()]));
        let got = rx.recv_timeout(Duration::from_secs(2)).expect("delivered");
        assert_eq!(got, vec!["x\ty".to_string(), "z".to_string()]);
    }
}
