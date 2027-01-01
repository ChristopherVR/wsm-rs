//! End-to-end tests: real servers on ephemeral loopback ports driven over HTTP.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use reqwest::{Method, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

const TOKEN: &str = "0123456789abcdef";
/// `webdav_secret(TOKEN)`: the WebDAV server's path secret (checked in `webdav_secret_split`).
const DAV: &str = "6e55a9336d70f01d0b938b3e74d36f157bcaa1540e99e7f999a349b2ee8611f2";

struct Fixture {
    bridge: Option<HostBridgeHandle>,
    dir: PathBuf,
    client: reqwest::Client,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wsm-host-bridge-test-{}",
            wsm_integration::random_token_hex(8).unwrap()
        ));
        std::fs::create_dir_all(dir.join("rw")).unwrap();
        std::fs::create_dir_all(dir.join("ro")).unwrap();
        std::fs::write(dir.join("ro").join("readme.txt"), b"read me").unwrap();
        std::fs::write(dir.join("outside.txt"), b"TOP SECRET").unwrap();
        let roots = vec![
            BridgeRoot {
                name: "rw".into(),
                host_path: dir.join("rw"),
                read_only: false,
                drive: false,
            },
            BridgeRoot {
                name: "ro".into(),
                host_path: dir.join("ro"),
                read_only: true,
                drive: false,
            },
        ];
        let cfg = HostBridgeConfig {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            drops_port: 0,
            webdav_port: 0,
            token: TOKEN.into(),
            roots,
            roots_provider: None,
            drops_dir: dir.join("drops"),
            interop: true,
            sign_in: None,
            airdrop: None,
            excluded_ports: Vec::new(),
        };
        let bridge = start_host_bridge(cfg).await.unwrap();
        Self {
            bridge: Some(bridge),
            dir,
            client: reqwest::Client::new(),
        }
    }

    fn bridge(&self) -> &HostBridgeHandle {
        self.bridge.as_ref().unwrap()
    }

    fn dav(&self, path: &str) -> String {
        format!(
            "http://127.0.0.1:{}/{DAV}/Host{path}",
            self.bridge().webdav_addr().port()
        )
    }

    fn drops(&self, path: &str) -> String {
        format!(
            "http://127.0.0.1:{}/{TOKEN}{path}",
            self.bridge().drops_addr().port()
        )
    }

    fn req(&self, method: &str, url: String) -> reqwest::RequestBuilder {
        self.client
            .request(Method::from_bytes(method.as_bytes()).unwrap(), url)
    }

    async fn send(&self, method: &str, url: String) -> (StatusCode, String) {
        let r = self.req(method, url).send().await.unwrap();
        let code = r.status();
        (code, r.text().await.unwrap())
    }

    async fn finish(mut self) {
        if let Some(b) = self.bridge.take() {
            b.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Raw HTTP/1.1 request (lets tests send paths and Host headers clients would normalize).
async fn raw(addr: SocketAddr, method: &str, path: &str, host: &str, extra: &str) -> (u16, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Length: 4\r\nConnection: close\r\n\r\nevil"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    let text = String::from_utf8_lossy(&buf).to_string();
    let code = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (code, body)
}

fn assert_absent(p: &Path) {
    assert!(!p.exists(), "{} must not exist on disk", p.display());
}

/// A request that names the ports macOS already has is held until they change.
#[tokio::test]
async fn host_ports_wait_for_a_change() {
    let t = Fixture::new().await;
    let started = std::time::Instant::now();
    let (_, body) = t.send("GET", t.drops("/host-ports?wait=20&known=1")).await;
    assert!(started.elapsed().as_secs() < 10, "a different list is answered at once");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let known: Vec<String> = json["ports"].as_array().unwrap().iter().map(ToString::to_string).collect();

    // Other programs on this host may open or close a port meanwhile, which also answers.
    let url = t.drops(&format!("/host-ports?wait=20&known={}", known.join(",")));
    let request = t.send("GET", url);
    let open = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        (40200..40300).step_by(7).find_map(|p| std::net::TcpListener::bind(("127.0.0.1", p)).ok())
    };
    let started = std::time::Instant::now();
    let ((code, body), listener) = tokio::join!(request, open);
    let port = listener.expect("a free port").local_addr().unwrap().port();
    assert_eq!(code, StatusCode::OK);
    assert!(started.elapsed().as_secs() < 15, "answered on the change, not at the end of the wait");
    assert_ne!(body, serde_json::json!({ "ports": json["ports"] }).to_string(), "port {port}");
    t.finish().await;
}

#[tokio::test]
async fn browser_handoff_requires_a_live_instance_and_an_authorized_post() {
    let t = Fixture::new().await;
    let url = t.drops("/interop/sign-in");
    assert_eq!(t.send("GET", url.clone()).await.0, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(t.send("POST", url).await.0, StatusCode::FORBIDDEN);
    t.finish().await;
}

#[tokio::test]
async fn token_required() {
    let f = Fixture::new().await;
    let dav_port = f.bridge().webdav_addr().port();
    let drops_port = f.bridge().drops_addr().port();
    for url in [
        format!("http://127.0.0.1:{dav_port}/Host/"),
        format!("http://127.0.0.1:{dav_port}/wrongtoken/Host/"),
        format!("http://127.0.0.1:{dav_port}/{TOKEN}x/Host/"),
        format!("http://127.0.0.1:{drops_port}/host-ports"),
        format!("http://127.0.0.1:{drops_port}/wrong/host-ports"),
    ] {
        let (code, _) = f.send("PROPFIND", url.clone()).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{url}");
    }
    let (code, _) = f.send("GET", f.drops("/host-ports")).await;
    assert_eq!(code, StatusCode::OK);
    f.finish().await;
}

#[tokio::test]
async fn host_header_allowlist() {
    let f = Fixture::new().await;
    let addr = f.bridge().drops_addr();
    let path = format!("/{TOKEN}/host-ports");
    for host in [
        "evil.example",
        "evil.example:47905",
        "127.0.0.2",
        "10.0.2.2.evil.example",
    ] {
        assert_eq!(raw(addr, "GET", &path, host, "").await.0, 403, "{host}");
    }
    for host in [
        "127.0.0.1",
        "localhost:47905",
        "10.0.2.2:1234",
        "[::1]:80",
        "LOCALHOST",
    ] {
        assert_eq!(raw(addr, "GET", &path, host, "").await.0, 200, "{host}");
    }
    let dav = f.bridge().webdav_addr();
    assert_eq!(
        raw(
            dav,
            "PROPFIND",
            &format!("/{DAV}/Host/"),
            "attacker.test",
            ""
        )
        .await
        .0,
        403
    );
    f.finish().await;
}

#[tokio::test]
async fn propfind_root_lists_roots() {
    let f = Fixture::new().await;
    let r = f
        .req("PROPFIND", f.dav("/"))
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let body = r.text().await.unwrap();
    assert!(
        body.contains(&format!("<D:href>/{DAV}/Host/</D:href>")),
        "{body}"
    );
    assert!(
        body.contains(&format!("<D:href>/{DAV}/Host/rw/</D:href>")),
        "{body}"
    );
    assert!(
        body.contains(&format!("<D:href>/{DAV}/Host/ro/</D:href>")),
        "{body}"
    );

    let r = f
        .req("PROPFIND", f.dav(""))
        .header("Depth", "0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let body = r.text().await.unwrap();
    assert!(!body.contains("/Host/rw/"), "{body}");

    let (code, body) = f.send("PROPFIND", f.dav("/ro")).await;
    assert_eq!(code, StatusCode::MULTI_STATUS);
    assert!(
        body.contains("readme.txt") && body.contains("<D:getcontentlength>7<"),
        "{body}"
    );
    let (code, _) = f.send("PROPFIND", f.dav("/nope")).await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let r = f.req("OPTIONS", f.dav("/")).send().await.unwrap();
    assert_eq!(r.headers()["DAV"], "1, 2");
    f.finish().await;
}

#[tokio::test]
async fn file_round_trip() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");

    let r = f
        .req("PUT", f.dav("/rw/a%20file.txt"))
        .body("hello world")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(
        std::fs::read(rw.join("a file.txt")).unwrap(),
        b"hello world"
    );
    let r = f
        .req("PUT", f.dav("/rw/a%20file.txt"))
        .body("hello there")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    let (code, body) = f.send("GET", f.dav("/rw/a%20file.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "hello there"));
    let r = f
        .req("GET", f.dav("/rw/a%20file.txt"))
        .header("Range", "bytes=6-8")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.headers()["Content-Range"], "bytes 6-8/11");
    assert_eq!(r.text().await.unwrap(), "the");
    let r = f
        .req("HEAD", f.dav("/rw/a%20file.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["Content-Length"], "11");

    // Chunked upload (Finder streams with Transfer-Encoding: chunked).
    let stream = futures::stream::iter(vec![
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"chunk1-")),
        Ok(bytes::Bytes::from_static(b"chunk2")),
    ]);
    let r = f
        .req("PUT", f.dav("/rw/chunked.bin"))
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(
        std::fs::read(rw.join("chunked.bin")).unwrap(),
        b"chunk1-chunk2"
    );

    assert_eq!(
        f.send("MKCOL", f.dav("/rw/sub")).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        f.send("MKCOL", f.dav("/rw/sub")).await.0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        f.send("MKCOL", f.dav("/rw/no/such")).await.0,
        StatusCode::CONFLICT
    );
    assert!(rw.join("sub").is_dir());

    let dest = f.dav("/rw/sub/b.txt");
    let r = f
        .req("MOVE", f.dav("/rw/a%20file.txt"))
        .header("Destination", dest)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_absent(&rw.join("a file.txt"));
    assert_eq!(
        std::fs::read(rw.join("sub").join("b.txt")).unwrap(),
        b"hello there"
    );

    // Destination given as an absolute path, and Overwrite: F against an existing file.
    let r = f
        .req("COPY", f.dav("/rw/sub/b.txt"))
        .header("Destination", format!("/{DAV}/Host/rw/c.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = f
        .req("COPY", f.dav("/rw/sub/b.txt"))
        .header("Destination", f.dav("/rw/c.txt"))
        .header("Overwrite", "F")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(std::fs::read(rw.join("c.txt")).unwrap(), b"hello there");

    // Directory copy, then move a directory into itself is refused.
    let r = f
        .req("COPY", f.dav("/rw/sub"))
        .header("Destination", f.dav("/rw/sub2"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert!(rw.join("sub2").join("b.txt").is_file());
    let r = f
        .req("MOVE", f.dav("/rw/sub"))
        .header("Destination", f.dav("/rw/sub/inner"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let (code, body) = f.send("PROPFIND", f.dav("/rw/")).await;
    assert_eq!(code, StatusCode::MULTI_STATUS);
    assert!(
        body.contains(&format!("/{DAV}/Host/rw/sub/</D:href>")),
        "{body}"
    );
    assert!(
        body.contains(&format!("/{DAV}/Host/rw/c.txt</D:href>")),
        "{body}"
    );

    assert_eq!(
        f.send("DELETE", f.dav("/rw/sub")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_absent(&rw.join("sub"));
    assert_eq!(
        f.send("DELETE", f.dav("/rw/c.txt")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_absent(&rw.join("c.txt"));
    assert_eq!(
        f.send("DELETE", f.dav("/rw/c.txt")).await.0,
        StatusCode::NOT_FOUND
    );

    let r = f
        .req("LOCK", f.dav("/rw/new.txt"))
        .body("<lockinfo/>")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let token = r.headers()["Lock-Token"].to_str().unwrap().to_string();
    assert!(token.starts_with("<opaquelocktoken:"), "{token}");
    let r = f
        .req("LOCK", f.dav("/rw/new.txt"))
        .header("If", format!("({token})"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["Lock-Token"].to_str().unwrap(), token);
    let r = f
        .req("UNLOCK", f.dav("/rw/new.txt"))
        .header("Lock-Token", token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        f.send("PROPPATCH", f.dav("/rw/sub2")).await.0,
        StatusCode::MULTI_STATUS
    );
    f.finish().await;
}

#[tokio::test]
async fn roots_cannot_be_deleted_or_moved() {
    let f = Fixture::new().await;
    for path in ["/rw", "/rw/", "/RW", "/", ""] {
        assert_eq!(
            f.send("DELETE", f.dav(path)).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    let r = f
        .req("MOVE", f.dav("/rw"))
        .header("Destination", f.dav("/rw2"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    std::fs::write(f.dir.join("rw").join("x.txt"), b"x").unwrap();
    for dest in ["/ro", "/rw", "/"] {
        let r = f
            .req("MOVE", f.dav("/rw/x.txt"))
            .header("Destination", f.dav(dest))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{dest}");
    }
    assert!(f.dir.join("rw").join("x.txt").is_file());
    assert!(f.dir.join("ro").join("readme.txt").is_file());
    assert_eq!(
        f.send("PUT", f.dav("/rw")).await.0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    f.finish().await;
}

#[tokio::test]
async fn finder_litter_stays_in_memory() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("doc.txt"), b"doc").unwrap();

    let r = f
        .req("PUT", f.dav("/rw/._doc.txt"))
        .body("appledouble")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = f
        .req("PUT", f.dav("/rw/.DS_Store"))
        .body("dsstore")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = f
        .req("PUT", f.dav("/ro/.DS_Store"))
        .body("ro-ok")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(
        f.send("MKCOL", f.dav("/rw/.Trashes")).await.0,
        StatusCode::CREATED
    );
    let r = f
        .req("PUT", f.dav("/rw/.Trashes/junk"))
        .body("j")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);

    assert_absent(&rw.join("._doc.txt"));
    assert_absent(&rw.join(".DS_Store"));
    assert_absent(&rw.join(".Trashes"));
    assert_absent(&f.dir.join("ro").join(".DS_Store"));

    let (code, body) = f.send("GET", f.dav("/rw/._doc.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "appledouble"));
    let (code, body) = f.send("GET", f.dav("/rw/.ds_store")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "dsstore"));
    let (code, body) = f.send("PROPFIND", f.dav("/rw/._doc.txt")).await;
    assert_eq!(code, StatusCode::MULTI_STATUS);
    assert!(body.contains("<D:getcontentlength>11<"), "{body}");
    let (code, body) = f.send("PROPFIND", f.dav("/rw/.Trashes")).await;
    assert_eq!(code, StatusCode::MULTI_STATUS);
    assert!(body.contains("/rw/.Trashes/junk<"), "{body}");

    // Litter is never listed, and on-disk litter is hidden too.
    std::fs::write(rw.join("._stale"), b"x").unwrap();
    let (_, listing) = f.send("PROPFIND", f.dav("/rw")).await;
    assert!(listing.contains("doc.txt</D:href>"), "{listing}");
    assert!(
        !listing.contains("._") && !listing.contains("DS_Store"),
        "{listing}"
    );

    let r = f
        .req("MOVE", f.dav("/rw/._doc.txt"))
        .header("Destination", f.dav("/rw/._renamed.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(
        f.send("GET", f.dav("/rw/._doc.txt")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.send("GET", f.dav("/rw/._renamed.txt")).await.0,
        StatusCode::OK
    );
    assert_absent(&rw.join("._renamed.txt"));

    assert_eq!(
        f.send("DELETE", f.dav("/rw/._renamed.txt")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        f.send("GET", f.dav("/rw/._renamed.txt")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.send("GET", f.dav("/rw/._never")).await.0,
        StatusCode::NOT_FOUND
    );
    f.finish().await;
}

#[tokio::test]
async fn read_only_root_rejects_writes() {
    let f = Fixture::new().await;
    let ro = f.dir.join("ro");
    let r = f
        .req("PUT", f.dav("/ro/new.txt"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = f
        .req("PUT", f.dav("/ro/readme.txt"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        f.send("MKCOL", f.dav("/ro/dir")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.send("DELETE", f.dav("/ro/readme.txt")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.send("LOCK", f.dav("/ro/readme.txt")).await.0,
        StatusCode::FORBIDDEN
    );
    let r = f
        .req("MOVE", f.dav("/ro/readme.txt"))
        .header("Destination", f.dav("/rw/stolen.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    std::fs::write(f.dir.join("rw").join("w.txt"), b"w").unwrap();
    let r = f
        .req("COPY", f.dav("/rw/w.txt"))
        .header("Destination", f.dav("/ro/w.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    // Copying out of a read-only root is fine.
    let r = f
        .req("COPY", f.dav("/ro/readme.txt"))
        .header("Destination", f.dav("/rw/readme.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);

    assert_eq!(std::fs::read(ro.join("readme.txt")).unwrap(), b"read me");
    assert_absent(&ro.join("new.txt"));
    assert_absent(&ro.join("dir"));
    assert_absent(&ro.join("w.txt"));
    let (code, body) = f.send("GET", f.dav("/ro/readme.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "read me"));
    f.finish().await;
}

#[tokio::test]
async fn drops_endpoints() {
    let f = Fixture::new().await;
    let drops = f.dir.join("drops");
    std::fs::write(drops.join("to-macos").join("hello world.txt"), b"to mac").unwrap();

    let (code, body) = f.send("GET", f.drops("/to-macos/hello%20world.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "to mac"));
    let r = f
        .req("HEAD", f.drops("/to-macos/hello%20world.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["Content-Length"], "6");
    assert_eq!(
        f.send("GET", f.drops("/to-macos/missing")).await.0,
        StatusCode::NOT_FOUND
    );

    let r = f
        .req("PUT", f.drops("/from-macos/from%20mac.bin"))
        .body(vec![7u8; 300_000])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let saved = drops.join("from-macos").join("from mac.bin");
    assert_eq!(r.text().await.unwrap(), format!("{}\n", saved.display()));
    assert_eq!(std::fs::read(&saved).unwrap(), vec![7u8; 300_000]);

    // A listener in the dev-port range shows up; Orchard's own ports never do.
    let mut probe = None;
    for port in (40100..40200).step_by(7) {
        if let Ok(l) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            probe = Some((l, port));
            break;
        }
    }
    let (code, body) = f.send("GET", f.drops("/host-ports")).await;
    assert_eq!(code, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let ports: Vec<u64> = json["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_u64().unwrap())
        .collect();
    assert!(ports.iter().all(|p| (1024..49152).contains(p)), "{ports:?}");
    assert!(
        !ports.contains(&47906) && !ports.contains(&47905),
        "{ports:?}"
    );
    for own in [
        f.bridge().drops_addr().port(),
        f.bridge().webdav_addr().port(),
    ] {
        assert!(!ports.contains(&u64::from(own)), "{ports:?}");
    }
    if let Some((_l, port)) = probe
        && cfg!(any(windows, target_os = "linux"))
    {
        assert!(ports.contains(&u64::from(port)), "{port} not in {ports:?}");
    }
    f.finish().await;
}

#[tokio::test]
async fn path_traversal_cannot_escape_roots() {
    let f = Fixture::new().await;
    let dav = f.bridge().webdav_addr();
    let drops = f.bridge().drops_addr();
    let host = "127.0.0.1";
    for tail in [
        "rw/../outside.txt",
        "rw/%2e%2e/outside.txt",
        "rw/%2E%2E/outside.txt",
        "rw/..%2foutside.txt",
        "rw/..%2Foutside.txt",
        "rw/..%5coutside.txt",
        "rw/%2e%2e%5coutside.txt",
        "rw/.%2e/outside.txt",
        "rw/sub/../../outside.txt",
        "../outside.txt",
        "%2e%2e/outside.txt",
        "rw/%00/outside.txt",
    ] {
        for method in ["GET", "PROPFIND"] {
            let (code, body) = raw(dav, method, &format!("/{DAV}/Host/{tail}"), host, "").await;
            assert_ne!(code, 200, "{method} {tail}");
            assert_ne!(code, 207, "{method} {tail}");
            assert!(!body.contains("TOP SECRET"), "{method} {tail}");
        }
        let (code, _) = raw(dav, "PUT", &format!("/{DAV}/Host/{tail}x"), host, "").await;
        assert!(code >= 400, "PUT {tail}: {code}");
    }
    // Raw backslashes in the request line.
    let (code, body) = raw(
        dav,
        "GET",
        &format!("/{DAV}/Host/rw\\..\\outside.txt"),
        host,
        "",
    )
    .await;
    assert_ne!(code, 200);
    assert!(!body.contains("TOP SECRET"));

    // Destination headers are validated the same way.
    std::fs::write(f.dir.join("rw").join("m.txt"), b"m").unwrap();
    for dest in [
        format!("/{DAV}/Host/rw/%2e%2e/escaped.txt"),
        format!("/{DAV}/Host/rw/..%5cescaped.txt"),
        format!("http://127.0.0.1/{DAV}/Host/rw/../escaped.txt"),
        "/Host/rw/escaped.txt".to_string(),
    ] {
        let (code, _) = raw(
            dav,
            "COPY",
            &format!("/{DAV}/Host/rw/m.txt"),
            host,
            &format!("Destination: {dest}\r\n"),
        )
        .await;
        assert!(code >= 400, "COPY -> {dest}: {code}");
    }
    assert_absent(&f.dir.join("escaped.txt"));
    assert_absent(&f.dir.join("outside.txtx"));

    for tail in ["..%2f..%2foutside.txt", "%2e%2e", "..%5c..%5coutside.txt"] {
        let (code, body) = raw(drops, "GET", &format!("/{TOKEN}/to-macos/{tail}"), host, "").await;
        assert_ne!(code, 200, "{tail}");
        assert!(!body.contains("TOP SECRET"));
        let (code, _) = raw(
            drops,
            "PUT",
            &format!("/{TOKEN}/from-macos/{tail}"),
            host,
            "",
        )
        .await;
        assert_ne!(code, 200, "{tail}");
    }
    assert_eq!(
        std::fs::read(f.dir.join("outside.txt")).unwrap(),
        b"TOP SECRET"
    );
    f.finish().await;
}

#[test]
fn proc_net_tcp_parser() {
    let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
   1: 0100007F:0016 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 2 1\n";
    assert_eq!(ports::parse_proc_net_tcp(text), vec![8080]);
}

#[test]
fn segment_validation() {
    assert_eq!(decode_segment("a%20b").as_deref(), Some("a b"));
    for bad in ["..", "%2e%2e", ".", "a%2fb", "a%5cb", "%00", "%ff"] {
        assert!(decode_segment(bad).is_none(), "{bad}");
    }
    if cfg!(windows) {
        for bad in [
            "C:", "a%3Ab", "CON", "nul.txt", "COM1", "trail.", "trail%20", "a*b",
        ] {
            assert!(decode_segment(bad).is_none(), "{bad}");
        }
    }
}

#[tokio::test]
async fn interop_runs_host_programs_in_the_mapped_folder() {
    use base64::Engine as _;
    let f = Fixture::new().await;
    std::fs::write(f.dir.join("rw").join("marker.txt"), b"x").unwrap();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "dir /B & echo oops 1>&2 & exit 3"])
    } else {
        ("sh", vec!["-c", "ls; echo oops >&2; exit 3"])
    };
    let r = f
        .client
        .post(f.drops("/interop/exec"))
        .json(&serde_json::json!({
            "program": program,
            "args": args,
            "cwd": "/Volumes/Host/rw",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: serde_json::Value = r.json().await.unwrap();
    let b64 = base64::engine::general_purpose::STANDARD;
    let out = String::from_utf8(b64.decode(v["stdout_b64"].as_str().unwrap()).unwrap()).unwrap();
    let err = String::from_utf8(b64.decode(v["stderr_b64"].as_str().unwrap()).unwrap()).unwrap();
    assert!(out.contains("marker.txt"), "ran in the mapped folder: {out}");
    assert!(err.contains("oops"));
    assert_eq!(v["exit_code"], 3);

    // A missing program reports 127 like a shell would.
    let v: serde_json::Value = f
        .client
        .post(f.drops("/interop/exec"))
        .json(&serde_json::json!({ "program": "orchard-no-such-program-xyz" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["exit_code"], 127);

    // Escaping a root with `..` is refused: the program falls back to the home folder.
    let roots = [BridgeRoot {
        name: "rw".into(),
        host_path: f.dir.join("rw"),
        read_only: false,
        drive: false,
    }];
    assert!(super::interop::host_cwd(&roots, "/Volumes/Host/rw/../..").is_none());
    assert!(super::interop::host_cwd(&roots, "/Volumes/Host/RW/.").is_some());
    assert!(super::interop::host_cwd(&roots, "/Users/orchard").is_none());
    // Only POST, and only with the token.
    let (code, _) = f.send("GET", f.drops("/interop/exec")).await;
    assert_eq!(code, StatusCode::METHOD_NOT_ALLOWED);
    let port = f.bridge().drops_addr().port();
    let r = f
        .client
        .post(format!("http://127.0.0.1:{port}/wrong/interop/exec"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    f.finish().await;
}

#[tokio::test]
async fn interop_is_forbidden_unless_enabled() {
    let dir = std::env::temp_dir().join(format!(
        "wsm-host-bridge-interop-off-{}",
        wsm_integration::random_token_hex(8).unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HostBridgeConfig::new(TOKEN, vec![], dir.join("drops"));
    cfg.drops_port = 0;
    cfg.webdav_port = 0;
    let bridge = start_host_bridge(cfg).await.unwrap();
    let r = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/{TOKEN}/interop/exec",
            bridge.drops_addr().port()
        ))
        .json(&serde_json::json!({ "program": "whoami" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    bridge.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn new_roots_appear_without_restart() {
    let dir = std::env::temp_dir().join(format!(
        "wsm-host-bridge-dyn-{}",
        wsm_integration::random_token_hex(8).unwrap()
    ));
    for d in ["first", "usb"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("usb").join("photo.txt"), b"usb data").unwrap();
    let root = |name: &str| BridgeRoot {
        name: name.into(),
        host_path: dir.join(name),
        read_only: false,
        drive: false,
    };
    let current = Arc::new(Mutex::new(vec![root("first")]));
    let provider = {
        let current = current.clone();
        RootsProvider::new(move || current.lock().unwrap().clone())
    };
    let mut cfg = HostBridgeConfig::new(TOKEN, vec![root("first")], dir.join("drops"));
    cfg.drops_port = 0;
    cfg.webdav_port = 0;
    cfg.roots_provider = Some(provider);
    let bridge = start_host_bridge(cfg).await.unwrap();
    let client = reqwest::Client::new();
    let dav = |p: &str| {
        format!(
            "http://127.0.0.1:{}/{DAV}/Host{p}",
            bridge.webdav_addr().port()
        )
    };
    let list_top = || async {
        client
            .request(Method::from_bytes(b"PROPFIND").unwrap(), dav("/"))
            .header("Depth", "1")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let usb_href = format!("<D:href>/{DAV}/Host/usb/</D:href>");

    let body = list_top().await;
    assert!(body.contains(&format!("<D:href>/{DAV}/Host/first/</D:href>")));
    assert!(!body.contains(&usb_href), "{body}");
    assert_eq!(
        client.get(dav("/usb/photo.txt")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // A drive is plugged in: the next top-level listing shows it, and it is usable at once.
    current.lock().unwrap().push(root("usb"));
    let body = list_top().await;
    assert!(body.contains(&usb_href), "{body}");
    let r = client.get(dav("/usb/photo.txt")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.text().await.unwrap(), "usb data");

    // ...and ejected again.
    current.lock().unwrap().retain(|r| r.name != "usb");
    assert!(!list_top().await.contains(&usb_href));
    assert_eq!(
        client.get(dav("/usb/photo.txt")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    bridge.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Directory link (symlink on Unix, junction on Windows: no privilege needed).
pub(super) fn make_dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// File symlink. On Windows this needs Developer Mode or the symlink privilege; callers skip
/// the file-link checks when it fails.
fn make_file_link(link: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}

#[tokio::test]
async fn links_cannot_escape_their_root() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    let secret_dir = f.dir.join("secret");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::write(secret_dir.join("key.txt"), b"TOP SECRET").unwrap();
    std::fs::write(rw.join("real.txt"), b"inside").unwrap();
    std::fs::create_dir_all(rw.join("tree")).unwrap();
    std::fs::write(rw.join("tree").join("ok.txt"), b"ok").unwrap();

    // Directory links: one escaping, one staying inside the root.
    assert!(make_dir_link(&rw.join("leakdir"), &secret_dir), "dir link");
    assert!(make_dir_link(&rw.join("innerdir"), &rw.join("tree")), "inner link");
    assert!(make_dir_link(&rw.join("tree").join("nested_leak"), &secret_dir));

    // Reads through an escaping directory link are refused, and it is not listed.
    let (code, _) = f.send("GET", f.dav("/rw/leakdir/key.txt")).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let r = f
        .req("PROPFIND", f.dav("/rw/leakdir/"))
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = f
        .req("PROPFIND", f.dav("/rw/"))
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    let body = r.text().await.unwrap();
    assert!(!body.contains("leakdir"), "{body}");
    assert!(body.contains("innerdir"), "{body}");

    // Writes through it never land outside the root.
    let r = f
        .req("PUT", f.dav("/rw/leakdir/new.txt"))
        .body("pwned")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_absent(&secret_dir.join("new.txt"));
    let (code, _) = f.send("MKCOL", f.dav("/rw/leakdir/sub")).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert_absent(&secret_dir.join("sub"));
    let r = f
        .req("COPY", f.dav("/rw/real.txt"))
        .header("Destination", f.dav("/rw/leakdir/copied.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_absent(&secret_dir.join("copied.txt"));
    let r = f
        .req("MOVE", f.dav("/rw/real.txt"))
        .header("Destination", f.dav("/rw/leakdir/moved.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_absent(&secret_dir.join("moved.txt"));
    assert!(rw.join("real.txt").exists());

    // Copying out of the link (or a tree containing one) never copies the outside content.
    let r = f
        .req("COPY", f.dav("/rw/leakdir/"))
        .header("Destination", f.dav("/rw/stolen/"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_absent(&rw.join("stolen"));
    let r = f
        .req("COPY", f.dav("/rw/tree/"))
        .header("Destination", f.dav("/rw/tree2/"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert!(rw.join("tree2").join("ok.txt").exists());
    assert_absent(&rw.join("tree2").join("nested_leak"));

    // Links that stay inside the root keep working.
    let r = f.client.get(f.dav("/rw/innerdir/ok.txt")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.text().await.unwrap(), "ok");

    // Deleting an escaping link removes only the link, never its target.
    let (code, _) = f.send("DELETE", f.dav("/rw/leakdir")).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert!(secret_dir.join("key.txt").exists());

    // File links (needs privilege on Windows; Unix/Docker always runs this part).
    let file_links = make_file_link(&rw.join("leak.txt"), &secret_dir.join("key.txt"))
        && make_file_link(&rw.join("dangling.txt"), &secret_dir.join("created.txt"));
    if file_links {
        let (code, body) = f.send("GET", f.dav("/rw/leak.txt")).await;
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert!(!body.contains("TOP SECRET"));
        let r = f
            .req("PUT", f.dav("/rw/leak.txt"))
            .body("overwritten")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert_eq!(std::fs::read(secret_dir.join("key.txt")).unwrap(), b"TOP SECRET");
        // A dangling link would create its target outside the root.
        let r = f
            .req("PUT", f.dav("/rw/dangling.txt"))
            .body("created")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert_absent(&secret_dir.join("created.txt"));
    } else {
        eprintln!("skipping file symlink checks: no symlink privilege");
    }

    f.finish().await;
}

#[tokio::test]
async fn webdav_secret_split() {
    assert_eq!(
        webdav_secret("abc"),
        "831f90e9e994c8c3dbd99b61418e6996266e4fd95856640abaf23bd7ec1e2609"
    );
    assert_eq!(webdav_secret(TOKEN), DAV);
    let f = Fixture::new().await;
    let dav_port = f.bridge().webdav_addr().port();
    let drops_port = f.bridge().drops_addr().port();
    // WebDAV (the macOS mount source, visible to every macOS user) takes only the derived secret.
    let (code, _) = f
        .send("PROPFIND", format!("http://127.0.0.1:{dav_port}/{TOKEN}/Host/"))
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert_eq!(f.send("PROPFIND", f.dav("/")).await.0, StatusCode::MULTI_STATUS);
    // ... and a Destination carrying the raw token is refused.
    std::fs::write(f.dir.join("rw").join("s.txt"), b"s").unwrap();
    let r = f
        .req("COPY", f.dav("/rw/s.txt"))
        .header("Destination", format!("/{TOKEN}/Host/rw/t.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_absent(&f.dir.join("rw").join("t.txt"));
    // The drops port (host programs via interop) never accepts the derived secret.
    for (method, path) in [
        ("GET", "host-ports"),
        ("POST", "interop/exec"),
        ("GET", "to-macos/x"),
        ("PUT", "from-macos/x"),
    ] {
        let (code, _) = f
            .send(method, format!("http://127.0.0.1:{drops_port}/{DAV}/{path}"))
            .await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{method} {path}");
    }
    assert_eq!(f.send("GET", f.drops("/host-ports")).await.0, StatusCode::OK);
    f.finish().await;
}

#[tokio::test]
async fn oversized_finder_metadata_is_refused_not_truncated() {
    let f = Fixture::new().await;
    let big = vec![b'x'; litter::MAX_ENTRY_BYTES + 1];
    let r = f
        .req("PUT", f.dav("/rw/._big.bin"))
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        f.send("GET", f.dav("/rw/._big.bin")).await.0,
        StatusCode::NOT_FOUND
    );
    // An existing sidecar is left untouched by a rejected replacement.
    let fits = vec![b'y'; 2 * 1024 * 1024];
    let r = f
        .req("PUT", f.dav("/rw/._big.bin"))
        .body(fits.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = f
        .req("PUT", f.dav("/rw/._big.bin"))
        .body(vec![b'z'; litter::MAX_ENTRY_BYTES + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let got = f
        .req("GET", f.dav("/rw/._big.bin"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(got[..] == fits[..], "sidecar changed by a refused PUT");
    assert_absent(&f.dir.join("rw").join("._big.bin"));
    f.finish().await;
}

/// `[[shared_folders]] read_only = true` must hold for the folder itself, not just its alias:
/// the drive root (`C`, `root`) exposes the same files read-write. The closest enclosing root
/// decides, so a writable share nested inside the read-only one stays writable.
#[tokio::test]
async fn read_only_share_cannot_be_written_through_another_root() {
    let dir = std::env::temp_dir().join(format!(
        "wsm-host-bridge-ro-{}",
        wsm_integration::random_token_hex(8).unwrap()
    ));
    let ro = dir.join("parent").join("ro");
    let inner = ro.join("inner");
    std::fs::create_dir_all(ro.join("sub")).unwrap();
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(ro.join("readme.txt"), b"read me").unwrap();
    std::fs::write(dir.join("w.txt"), b"w").unwrap();
    let roots = vec![
        BridgeRoot {
            name: "all".into(),
            host_path: dir.clone(),
            read_only: false,
            drive: false,
        },
        BridgeRoot {
            name: "ro".into(),
            host_path: ro.clone(),
            read_only: true,
            drive: false,
        },
        BridgeRoot {
            name: "rwin".into(),
            host_path: inner.clone(),
            read_only: false,
            drive: false,
        },
    ];
    let mut cfg = HostBridgeConfig::new(TOKEN, roots, dir.join("drops"));
    cfg.drops_port = 0;
    cfg.webdav_port = 0;
    let bridge = start_host_bridge(cfg).await.unwrap();
    let port = bridge.webdav_addr().port();
    let url = |p: &str| format!("http://127.0.0.1:{port}/{DAV}/Host{p}");
    let client = reqwest::Client::new();
    let send = |method: &str, p: &str, dest: Option<&str>, body: &'static str| {
        let mut r = client.request(Method::from_bytes(method.as_bytes()).unwrap(), url(p));
        if let Some(d) = dest {
            r = r.header("Destination", url(d));
        }
        async move { r.body(body).send().await.unwrap().status() }
    };

    let mut refused = vec![
        ("PUT", "/all/parent/ro/new.txt", None),
        ("PUT", "/all/parent/ro/readme.txt", None),
        ("MKCOL", "/all/parent/ro/dir", None),
        ("DELETE", "/all/parent/ro/readme.txt", None),
        ("DELETE", "/all/parent/ro/sub", None),
        ("DELETE", "/all/parent/ro", None),
        // Removing or moving a folder that contains the read-only one.
        ("DELETE", "/all/parent", None),
        ("MOVE", "/all/parent", Some("/all/moved")),
        ("MOVE", "/all/parent/ro/readme.txt", Some("/all/stolen.txt")),
        ("MOVE", "/all/w.txt", Some("/all/parent/ro/w.txt")),
        ("COPY", "/all/w.txt", Some("/all/parent/ro/w.txt")),
        ("COPY", "/all/w.txt", Some("/all/parent/ro/readme.txt")),
        ("COPY", "/all/w.txt", Some("/all/parent")),
        ("LOCK", "/all/parent/ro/readme.txt", None),
    ];
    if cfg!(windows) {
        // NTFS is case-insensitive: another spelling is the same folder.
        refused.push(("PUT", "/all/PARENT/Ro/new.txt", None));
        refused.push(("DELETE", "/all/Parent/RO/readme.txt", None));
    }
    for (method, p, dest) in refused {
        assert_eq!(
            send(method, p, dest, "evil").await,
            StatusCode::FORBIDDEN,
            "{method} {p} -> {dest:?}"
        );
    }
    // Writes next to (not inside) the read-only folder still work.
    assert_eq!(
        send("PUT", "/all/parent/ok.txt", None, "ok").await,
        StatusCode::CREATED
    );
    assert_eq!(
        send("COPY", "/all/parent/ro/readme.txt", Some("/all/copy.txt"), "").await,
        StatusCode::CREATED
    );
    assert_eq!(
        send("DELETE", "/all/parent/ok.txt", None, "").await,
        StatusCode::NO_CONTENT
    );

    // The writable share nested inside the read-only one, through either root.
    for (method, p, dest, want) in [
        ("PUT", "/all/parent/ro/inner/a.txt", None, StatusCode::CREATED),
        ("PUT", "/rwin/b.txt", None, StatusCode::CREATED),
        ("MKCOL", "/all/parent/ro/inner/d", None, StatusCode::CREATED),
        ("MOVE", "/all/parent/ro/inner/a.txt", Some("/all/parent/ro/inner/a2.txt"), StatusCode::CREATED),
        ("DELETE", "/rwin/b.txt", None, StatusCode::NO_CONTENT),
        ("DELETE", "/all/parent/ro/inner/d", None, StatusCode::NO_CONTENT),
        // The nested share's folder itself is an entry of the read-only folder.
        ("DELETE", "/all/parent/ro/inner", None, StatusCode::FORBIDDEN),
        ("MOVE", "/all/parent/ro/inner", Some("/all/elsewhere"), StatusCode::FORBIDDEN),
        // Out of the writable share into the read-only folder around it.
        ("MOVE", "/rwin/a2.txt", Some("/all/parent/ro/a3.txt"), StatusCode::FORBIDDEN),
        ("COPY", "/rwin/a2.txt", Some("/all/parent/ro/a3.txt"), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(send(method, p, dest, "x").await, want, "{method} {p} -> {dest:?}");
    }
    assert_eq!(std::fs::read(inner.join("a2.txt")).unwrap(), b"x");
    assert_absent(&ro.join("a3.txt"));
    assert_absent(&dir.join("elsewhere"));

    assert_eq!(std::fs::read(ro.join("readme.txt")).unwrap(), b"read me");
    assert!(ro.join("sub").is_dir());
    assert_absent(&ro.join("new.txt"));
    assert_absent(&ro.join("dir"));
    assert_absent(&ro.join("w.txt"));
    assert_absent(&dir.join("moved"));
    assert_eq!(std::fs::read(dir.join("copy.txt")).unwrap(), b"read me");
    bridge.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// `[automount] read_only = true`: macOS can write nowhere on a drive, except in a shared folder
/// that is writable itself, and there only by the folder's own name. What does not go through the
/// share (drag out of macOS) still works.
#[tokio::test]
async fn read_only_drive_refuses_writes_outside_writable_shares() {
    let dir = std::env::temp_dir().join(format!(
        "wsm-host-bridge-drive-{}",
        wsm_integration::random_token_hex(8).unwrap()
    ));
    let (work, archive) = (dir.join("work"), dir.join("work").join("archive"));
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::write(dir.join("doc.txt"), b"doc").unwrap();
    std::fs::write(archive.join("old.txt"), b"old").unwrap();
    let root = |name: &str, path: &Path, read_only: bool, drive: bool| BridgeRoot {
        name: name.into(),
        host_path: path.to_path_buf(),
        read_only,
        drive,
    };
    let start = |roots: Vec<BridgeRoot>| {
        let mut cfg = HostBridgeConfig::new(TOKEN, roots, dir.join("drops"));
        cfg.drops_port = 0;
        cfg.webdav_port = 0;
        start_host_bridge(cfg)
    };
    let client = reqwest::Client::new();
    let send = |port: u16, method: &str, p: &str, dest: Option<&str>| {
        let url = |p: &str| format!("http://127.0.0.1:{port}/{DAV}/Host{p}");
        let mut r = client.request(Method::from_bytes(method.as_bytes()).unwrap(), url(p));
        if let Some(d) = dest {
            r = r.header("Destination", url(d));
        }
        let r = r.body(if method == "PUT" { "x" } else { "" });
        async move { r.send().await.unwrap().status() }
    };

    let bridge = start(vec![
        root("D", &dir, true, true),
        root("Work", &work, false, false),
        root("Archive", &archive, true, false),
    ])
    .await
    .unwrap();
    let port = bridge.webdav_addr().port();
    let (no, created, done) = (StatusCode::FORBIDDEN, StatusCode::CREATED, StatusCode::NO_CONTENT);
    for (method, p, dest, want) in [
        ("GET", "/D/doc.txt", None, StatusCode::OK),
        ("PUT", "/D/new.txt", None, no),
        ("PUT", "/D/doc.txt", None, no),
        ("MKCOL", "/D/dir", None, no),
        ("DELETE", "/D/doc.txt", None, no),
        ("LOCK", "/D/doc.txt", None, no),
        ("MOVE", "/D/doc.txt", Some("/D/moved.txt"), no),
        ("MOVE", "/D/doc.txt", Some("/Work/moved.txt"), no),
        // The writable folder, by its own name only.
        ("PUT", "/D/work/a.txt", None, no),
        ("DELETE", "/D/work", None, no),
        ("PUT", "/Work/a.txt", None, created),
        ("LOCK", "/Work/a.txt", None, StatusCode::OK),
        ("MKCOL", "/Work/dir", None, created),
        ("MOVE", "/Work/a.txt", Some("/Work/b.txt"), created),
        ("COPY", "/D/doc.txt", Some("/Work/doc.txt"), created),
        ("COPY", "/Work/b.txt", Some("/D/b.txt"), no),
        ("MOVE", "/Work/b.txt", Some("/D/b.txt"), no),
        ("DELETE", "/Work/dir", None, done),
        // A read-only folder inside the writable one.
        ("PUT", "/Work/archive/new.txt", None, no),
        ("DELETE", "/Work/archive", None, no),
        ("PUT", "/Archive/new.txt", None, no),
    ] {
        assert_eq!(send(port, method, p, dest).await, want, "{method} {p} -> {dest:?}");
    }
    assert_eq!(dir_names(&dir), ["doc.txt", "drops", "work"]);
    assert_eq!(dir_names(&work), ["archive", "b.txt", "doc.txt"]);
    assert_eq!(dir_names(&archive), ["old.txt"]);
    assert_eq!(std::fs::read(dir.join("doc.txt")).unwrap(), b"doc");

    // Files dragged or copied out of macOS are uploaded to the drops server, on this same drive.
    let drop = format!("http://127.0.0.1:{}/{TOKEN}/from-macos/note.txt", bridge.drops_addr().port());
    assert!(client.put(drop).body("dropped").send().await.unwrap().status().is_success());
    assert_eq!(std::fs::read(dir.join("drops").join("from-macos").join("note.txt")).unwrap(), b"dropped");
    bridge.shutdown().await;

    // A shared folder that is the whole drive keeps its own setting too, in both directions.
    for (drive_ro, share_ro) in [(true, false), (false, true)] {
        let bridge = start(vec![root("D", &dir, drive_ro, true), root("All", &dir, share_ro, false)]).await.unwrap();
        let port = bridge.webdav_addr().port();
        assert_eq!(send(port, "PUT", "/D/x.txt", None).await, no, "drive {drive_ro}, share {share_ro}");
        assert_eq!(send(port, "PUT", "/All/x.txt", None).await, if share_ro { no } else { created });
        bridge.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn automount_read_only_reaches_the_drives_of_this_host() {
    let share = wsm_core::SharedFolderConfig {
        tag: "t".into(),
        host_path: std::env::temp_dir(),
        guest_mount: "/Volumes/Host/Temp".into(),
        read_only: false,
    };
    for read_only in [false, true] {
        let automount = wsm_core::AutomountConfig { read_only, ..Default::default() };
        let cfg = HostBridgeConfig::for_this_host(TOKEN, std::slice::from_ref(&share), &automount);
        let drives: Vec<_> = cfg.roots.iter().filter(|r| r.drive).collect();
        assert!(!drives.is_empty() && drives.iter().all(|r| r.read_only == read_only));
        assert!(cfg.roots.iter().any(|r| r.name == "Temp" && !r.read_only));
        // The list that is made again while wsmd runs (a USB stick) follows it too.
        assert_eq!((cfg.roots_provider.unwrap().0)(), cfg.roots);
    }
}

#[test]
fn daemon_ports_are_excluded() {
    let mut cfg = HostBridgeConfig::new(TOKEN, vec![], PathBuf::from("drops"));
    let mut d = wsm_core::DaemonConfig::for_instance(0);
    d.control_addr = "127.0.0.1:12000".into();
    d.guest_agent_addr = "/run/agent.sock".into();
    d.qmp_addr = "127.0.0.1:12002".into();
    d.vnc_addr = "127.0.0.1:12003".into();
    d.webdriver_port = 12004;
    cfg.exclude_daemon_ports(&d);
    for p in [12000, 12002, 12003, 12004, 47905, 47906] {
        assert!(cfg.excluded_ports.contains(&p), "{p}");
    }
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// macOS saves a document by writing a temporary file and moving it over the original.
#[tokio::test]
async fn finder_safe_save_over_webdav() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("doc.txt"), b"version 1").unwrap();
    let r = f
        .req("PUT", f.dav("/rw/doc.txt.sb-5a1e-Xq"))
        .body("version 2")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = f
        .req("MOVE", f.dav("/rw/doc.txt.sb-5a1e-Xq"))
        .header("Destination", f.dav("/rw/doc.txt"))
        .header("Overwrite", "T")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let (code, body) = f.send("GET", f.dav("/rw/doc.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "version 2"));
    assert_eq!(dir_names(&rw), ["doc.txt"]);

    // Overwrite: F still refuses, and keeps both.
    std::fs::write(rw.join("other.txt"), b"other").unwrap();
    let r = f
        .req("MOVE", f.dav("/rw/other.txt"))
        .header("Destination", f.dav("/rw/doc.txt"))
        .header("Overwrite", "F")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(std::fs::read(rw.join("doc.txt")).unwrap(), b"version 2");
    assert_eq!(std::fs::read(rw.join("other.txt")).unwrap(), b"other");
    f.finish().await;
}

/// The client disconnects half way through a PUT: the original file keeps its content and no
/// temporary file is left behind.
#[tokio::test]
async fn aborted_put_keeps_the_original() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("doc.txt"), b"the original document").unwrap();
    let addr = f.bridge().webdav_addr();
    for (framing, partial) in [
        ("Content-Length: 1000\r\n", "only a few bytes".to_string()),
        (
            "Transfer-Encoding: chunked\r\n",
            "5\r\nhello\r\n5\r\nworld\r\n".to_string(),
        ),
    ] {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "PUT /{DAV}/Host/rw/doc.txt HTTP/1.1\r\nHost: 127.0.0.1\r\n{framing}\r\n{partial}"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        // Mid-upload: the data goes to a temporary file, the original is untouched.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let in_temp = |names: &[String]| names.iter().any(|n| n.starts_with(".orchard-tmp-put-"));
        while !in_temp(&dir_names(&rw)) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let names = dir_names(&rw);
        assert!(in_temp(&names), "{framing}: {names:?}");
        assert_eq!(
            std::fs::read(rw.join("doc.txt")).unwrap(),
            b"the original document"
        );
        drop(s);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while dir_names(&rw) != ["doc.txt"] && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(dir_names(&rw), ["doc.txt"], "{framing}");
        assert_eq!(
            std::fs::read(rw.join("doc.txt")).unwrap(),
            b"the original document",
            "{framing}"
        );
    }
    f.finish().await;
}

/// Temporary entries (a PUT in flight, a crash leftover) are never shown to macOS.
#[tokio::test]
async fn bridge_temporaries_are_not_listed() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("a.txt"), b"a").unwrap();
    std::fs::write(rw.join(".orchard-tmp-put-1-0"), b"half").unwrap();
    std::fs::create_dir(rw.join(".orchard-tmp-aside-1-1")).unwrap();
    let r = f
        .req("PROPFIND", f.dav("/rw/"))
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    let body = r.text().await.unwrap();
    assert!(body.contains("a.txt"), "{body}");
    assert!(!body.contains("orchard-tmp"), "{body}");
    f.finish().await;
}

/// Another Windows program holds a file open without delete sharing, so it cannot be renamed:
/// MOVE fails and the item it would have replaced is still there.
#[cfg(windows)]
#[tokio::test]
async fn move_blocked_by_an_open_file_keeps_the_destination() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    let open_excl = |p: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(p)
            .unwrap()
    };
    let mv = |from: &'static str, to: &'static str| {
        f.req("MOVE", f.dav(from))
            .header("Destination", f.dav(to))
            .send()
    };

    // File over file, the source is open.
    std::fs::write(rw.join("new.txt"), b"new").unwrap();
    std::fs::write(rw.join("old.txt"), b"precious").unwrap();
    let h = open_excl(&rw.join("new.txt"));
    let r = mv("/rw/new.txt", "/rw/old.txt").await.unwrap();
    assert!(r.status().is_client_error() || r.status().is_server_error());
    drop(h);
    assert_eq!(std::fs::read(rw.join("old.txt")).unwrap(), b"precious");
    assert_eq!(std::fs::read(rw.join("new.txt")).unwrap(), b"new");

    // Folder over folder, a file inside the source is open: the destination was set aside and
    // is put back.
    std::fs::create_dir_all(rw.join("newdir")).unwrap();
    std::fs::write(rw.join("newdir").join("busy.txt"), b"busy").unwrap();
    std::fs::create_dir_all(rw.join("olddir").join("deep")).unwrap();
    std::fs::write(rw.join("olddir").join("deep").join("keep.txt"), b"precious").unwrap();
    let h = open_excl(&rw.join("newdir").join("busy.txt"));
    let r = mv("/rw/newdir", "/rw/olddir").await.unwrap();
    assert!(!r.status().is_success(), "{}", r.status());
    drop(h);
    assert_eq!(
        std::fs::read(rw.join("olddir").join("deep").join("keep.txt")).unwrap(),
        b"precious"
    );
    assert!(rw.join("newdir").join("busy.txt").is_file());

    // The destination is the open one: it cannot be replaced, and stays.
    let h = open_excl(&rw.join("olddir").join("deep").join("keep.txt"));
    let r = mv("/rw/newdir", "/rw/olddir").await.unwrap();
    assert!(!r.status().is_success(), "{}", r.status());
    drop(h);
    assert_eq!(
        std::fs::read(rw.join("olddir").join("deep").join("keep.txt")).unwrap(),
        b"precious"
    );
    assert_eq!(dir_names(&rw), ["new.txt", "newdir", "old.txt", "olddir"]);

    // Once nothing holds them, the same MOVEs replace.
    assert_eq!(
        mv("/rw/newdir", "/rw/olddir").await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert!(rw.join("olddir").join("busy.txt").is_file());
    assert_absent(&rw.join("olddir").join("deep"));
    assert_eq!(
        mv("/rw/new.txt", "/rw/old.txt").await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(dir_names(&rw), ["old.txt", "olddir"]);
    f.finish().await;
}

#[tokio::test]
async fn range_requests() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("ten.txt"), b"0123456789").unwrap();
    std::fs::write(rw.join("empty.txt"), b"").unwrap();
    let get = |path: &'static str, range: &'static str| {
        let req = f.req("GET", f.dav(path)).header("Range", range);
        async move {
            let r = req.send().await.unwrap();
            let code = r.status();
            let cr = r
                .headers()
                .get("Content-Range")
                .map(|v| v.to_str().unwrap().to_string());
            let cl = r.headers()["Content-Length"].to_str().unwrap().to_string();
            (code, cr, cl, r.text().await.unwrap())
        }
    };
    let unsat = |size: u64| {
        (
            StatusCode::RANGE_NOT_SATISFIABLE,
            Some(format!("bytes */{size}")),
            "0".to_string(),
            String::new(),
        )
    };
    let whole = || (StatusCode::OK, None, "10".to_string(), "0123456789".to_string());
    let part = |cr: &str, body: &str| {
        (
            StatusCode::PARTIAL_CONTENT,
            Some(cr.to_string()),
            body.len().to_string(),
            body.to_string(),
        )
    };
    assert_eq!(get("/rw/ten.txt", "bytes=-0").await, unsat(10));
    assert_eq!(get("/rw/ten.txt", "bytes=5-2").await, whole());
    assert_eq!(get("/rw/ten.txt", "bytes=10-").await, unsat(10));
    assert_eq!(get("/rw/ten.txt", "bytes=20-30").await, unsat(10));
    assert_eq!(get("/rw/ten.txt", "bytes=-3").await, part("bytes 7-9/10", "789"));
    assert_eq!(
        get("/rw/ten.txt", "bytes=-50").await,
        part("bytes 0-9/10", "0123456789")
    );
    assert_eq!(get("/rw/ten.txt", "bytes=8-100").await, part("bytes 8-9/10", "89"));
    assert_eq!(get("/rw/ten.txt", "bytes=99999999999999999999999-").await, whole());
    assert_eq!(get("/rw/ten.txt", "bytes=0-1,4-5").await, whole());
    assert_eq!(get("/rw/ten.txt", "bytes=+5-").await, whole());
    assert_eq!(get("/rw/empty.txt", "bytes=0-0").await, unsat(0));
    assert_eq!(get("/rw/empty.txt", "bytes=-5").await, unsat(0));
    assert_eq!(get("/rw/empty.txt", "bytes=0-").await, unsat(0));
    let (code, body) = f.send("GET", f.dav("/rw/empty.txt")).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, ""));
    f.finish().await;
}

#[tokio::test]
async fn destination_parsing() {
    let f = Fixture::new().await;
    let rw = f.dir.join("rw");
    std::fs::write(rw.join("s.txt"), b"s").unwrap();
    let port = f.bridge().webdav_addr().port();
    let copy = |dest: String| {
        f.req("COPY", f.dav("/rw/s.txt"))
            .header("Destination", dest)
            .send()
    };
    // Query strings are not part of the name.
    let r = copy(format!("{}?x=1", f.dav("/rw/q.txt"))).await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert!(rw.join("q.txt").is_file());
    // Percent-encoded names decode exactly once.
    let r = copy(f.dav("/rw/a%20b%2525.txt")).await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert!(rw.join("a b%25.txt").is_file());
    for (dest, want) in [
        // The secret must be a whole path segment.
        (
            format!("http://127.0.0.1:{port}/{DAV}x/Host/rw/t.txt"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("http://127.0.0.1:{port}/{DAV}Host/rw/t.txt"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("http://127.0.0.1:{port}/{}/Host/rw/t.txt", &DAV[..63]),
            StatusCode::FORBIDDEN,
        ),
        // Outside /Host.
        (format!("/{DAV}/Other/t.txt"), StatusCode::BAD_GATEWAY),
        (format!("/{DAV}/Hostx/t.txt"), StatusCode::BAD_GATEWAY),
        // Encoded separators and dot segments never select another folder.
        (format!("/{DAV}/Host/rw/a%2Fb.txt"), StatusCode::BAD_REQUEST),
        (format!("/{DAV}/Host/rw/a%5Cb.txt"), StatusCode::BAD_REQUEST),
        (format!("/{DAV}/Host/rw/%2e%2e/ro/t.txt"), StatusCode::BAD_REQUEST),
        (format!("/{DAV}/Host/rw/%C3%28.txt"), StatusCode::BAD_REQUEST),
        ("not a uri at all".to_string(), StatusCode::BAD_REQUEST),
    ] {
        let r = copy(dest.clone()).await.unwrap();
        assert_eq!(r.status(), want, "{dest}");
    }
    let r = f
        .req("COPY", f.dav("/rw/s.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "missing Destination");
    assert_eq!(dir_names(&rw), ["a b%25.txt", "q.txt", "s.txt"]);
    f.finish().await;
}
