//! 학습 노트(/)와 DB 그림책(/guide)을 localhost에서 보여 준다.
//! 파일이 바뀌면 열린 화면이 스스로 갱신된다.
//! HTML 파일은 고치지 않고, 보낼 때만 갱신용 스크립트를 덧붙인다.
//!
//! 실행 (저장소 루트에서):
//!     rustc -O study/serve.rs -o study/serve && ./study/serve
//! 그다음 http://127.0.0.1:8765 를 연다. 끄려면 Ctrl-C.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

const ADDR: &str = "127.0.0.1:8765";

const RELOAD: &str = r#"<script>
(() => {
  const KEY = "book-view";
  const saved = sessionStorage.getItem(KEY);
  if (saved) {
    sessionStorage.removeItem(KEY);
    const view = JSON.parse(saved);
    document.querySelectorAll("details").forEach((d, i) => { if (view.open.includes(i)) d.open = true; });
    scrollTo({ top: view.y, behavior: "instant" });
  }
  let seen = null;
  setInterval(async () => {
    try {
      const now = await (await fetch("/version", { cache: "no-store" })).text();
      if (seen !== null && now !== seen) {
        const open = [...document.querySelectorAll("details")].flatMap((d, i) => d.open ? [i] : []);
        sessionStorage.setItem(KEY, JSON.stringify({ y: scrollY, open }));
        location.reload();
      }
      seen = now;
    } catch (_) {}
  }, 2000);
})();
</script>
"#;

/// 보여 줄 두 HTML 파일의 위치.
struct Pages {
    note: PathBuf,
    guide: PathBuf,
}

impl Pages {
    /// 실행 파일이 `study/` 안에 있다고 보고 경로를 정한다.
    fn next_to(study: &Path) -> Pages {
        Pages {
            note: study.join("notebook.html"),
            guide: study.join("../docs/learning/0003-db-guide.html"),
        }
    }

    /// 두 파일 중 더 최근에 바뀐 시각. 브라우저가 이 값이 달라지면 새로 연다.
    fn version(&self) -> u128 {
        [&self.note, &self.guide]
            .iter()
            .filter_map(|file| fs::metadata(file).ok()?.modified().ok())
            .filter_map(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_nanos())
            .max()
            .unwrap_or(0)
    }
}

fn main() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let study = exe.parent().expect("실행 파일에는 상위 폴더가 있다");
    let listener = TcpListener::bind(ADDR)?;
    println!("http://{ADDR}");

    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("접속 받기 실패: {e}");
                continue;
            }
        };
        let pages = Pages::next_to(study);
        // 접속마다 스레드 하나. 브라우저가 미리 열어 둔 빈 접속이
        // 다른 요청을 막지 않게 한다.
        thread::spawn(move || {
            if let Err(e) = handle(stream, &pages) {
                eprintln!("요청 처리 실패: {e}");
            }
        });
    }
    Ok(())
}

fn handle(mut stream: TcpStream, pages: &Pages) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;

    // 첫 줄("GET /guide HTTP/1.1")에서 경로를 얻고, 나머지 헤더는 읽고 버린다.
    let mut reader = BufReader::new(&stream);
    let mut request = String::new();
    if reader.read_line(&mut request).is_err() || request.is_empty() {
        return Ok(()); // 아무것도 보내지 않은 접속
    }
    let mut header = String::new();
    while reader.read_line(&mut header)? > 2 {
        header.clear();
    }

    match request.split_whitespace().nth(1) {
        Some("/version") => reply(
            &mut stream,
            "200 OK",
            "text/plain",
            &pages.version().to_string(),
        ),
        Some("/") => page(&mut stream, &pages.note),
        Some("/guide") => page(&mut stream, &pages.guide),
        _ => reply(&mut stream, "404 Not Found", "text/plain", "없는 주소"),
    }
}

fn page(stream: &mut TcpStream, file: &Path) -> std::io::Result<()> {
    let html = fs::read_to_string(file)?;
    let html = html.replacen("</body>", &format!("{RELOAD}</body>"), 1);
    reply(stream, "200 OK", "text/html; charset=utf-8", &html)
}

fn reply(stream: &mut TcpStream, status: &str, kind: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
