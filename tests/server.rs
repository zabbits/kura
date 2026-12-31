use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use kura::config::{Config, OidcConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "one-time-token-for-tests";
const ORIGIN: &str = "http://localhost:8080";
const STUDIO: &str = "/api/admin/";
const TEMPLATE: &str = r#"<!doctype html><head><title>KURA_PAGE_TITLE</title>
<script>/*KURA_CONFIG*/</script><script>window.__MANIFEST__=/*KURA_MANIFEST*/;</script></head>
<body>KURA_SITE_TITLE KURA_DESCRIPTION</body>"#;

fn config(root: &Path) -> Config {
    let web = root.join("dist");
    fs::create_dir_all(web.join("gallery")).unwrap();
    fs::create_dir_all(web.join("dashboard")).unwrap();
    fs::write(web.join("gallery/index.html"), TEMPLATE).unwrap();
    fs::write(web.join("dashboard/index.html"), "studio").unwrap();
    Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        origin: ORIGIN.into(),
        data: root.join("data"),
        photos: root.join("photos"),
        web,
        max_bytes: 24 * 1024 * 1024,
        github: None,
        oidc: None,
        password_login: None,
        setup: Some(TOKEN.into()),
        exiftool: exiftool(),
    }
}

fn exiftool() -> PathBuf {
    std::env::var_os("EXIFTOOL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| "exiftool".into())
}

struct Site {
    root: TempDir,
    router: Router,
    _service: kura::Server,
    cookie: String,
}

impl Site {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self::open(root).await
    }
    async fn open(root: TempDir) -> Self {
        let cfg = config(root.path());
        Self::with_config(root, cfg).await
    }
    async fn with_config(root: TempDir, cfg: Config) -> Self {
        let service = kura::build(cfg).await.unwrap();
        Self {
            root,
            router: service.router.clone(),
            _service: service,
            cookie: String::new(),
        }
    }

    async fn request(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        expected: u16,
    ) -> (axum::http::HeaderMap, Vec<u8>) {
        let mut req = Request::builder()
            .uri(uri)
            .method(method)
            .header(header::COOKIE, &self.cookie);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let response = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 32 * 1024 * 1024).await.unwrap().to_vec();
        assert_eq!(
            parts.status,
            StatusCode::from_u16(expected).unwrap(),
            "{method} {uri} → {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(500)])
        );
        (parts.headers, bytes)
    }

    async fn get(&self, uri: &str) -> Value {
        let (_, bytes) = self.request("GET", uri, &[], vec![], 200).await;
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn data(&self, method: &str, uri: &str, data: Value, expected: u16) -> Value {
        let (_, bytes) = self
            .request(
                method,
                uri,
                &[("content-type", "application/json"), ("origin", ORIGIN)],
                data.to_string().into_bytes(),
                expected,
            )
            .await;
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        }
    }

    async fn sign_in(&mut self, create: bool) {
        let path = if create {
            "/api/admin/setup"
        } else {
            "/api/admin/login"
        };
        let (headers, _) = self
            .request(
                "POST",
                path,
                &[("content-type", "application/json")],
                credentials().to_string().into_bytes(),
                200,
            )
            .await;
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax"));
        self.cookie = set.split(';').next().unwrap().to_owned();
    }

    async fn upload(&self, folder: &str, files: &[(&str, &[u8])], expected: u16) -> Value {
        let mut body=format!("--test\r\nContent-Disposition: form-data; name=\"folder\"\r\n\r\n{folder}\r\n--test\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\n[\"Color\"]\r\n").into_bytes();
        for (name, bytes) in files {
            body.extend_from_slice(format!("--test\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--test--\r\n");
        let (_, result) = self
            .request(
                "POST",
                "/api/admin/uploads",
                &[("content-type", "multipart/form-data; boundary=test")],
                body,
                expected,
            )
            .await;
        serde_json::from_slice(&result).unwrap()
    }

    async fn task(&self, response: Value, success: bool) -> Value {
        let id = response["id"].as_str().unwrap();
        let mut job = self.wait_for_job(id).await;
        if job["kind"] == "upload" {
            let jobs = self.get("/api/admin/jobs").await;
            let mut children = 0;
            for child in jobs
                .as_array()
                .unwrap()
                .iter()
                .filter(|j| j["uploadId"] == id)
            {
                children += 1;
                assert_eq!(child["kind"], "process");
                let processing = self.wait_for_job(child["id"].as_str().unwrap()).await;
                if job["state"] == "done"
                    && (job["kind"] == "upload" || processing["state"] == "failed")
                {
                    job = processing;
                }
            }
            if success {
                assert!(children > 0, "Missing processing job");
            }
        }
        assert_eq!(
            job["state"],
            if success { "done" } else { "failed" },
            "{job}"
        );
        job
    }

    async fn wait_for_job(&self, id: &str) -> Value {
        let wait = async {
            loop {
                let rows = self.get("/api/admin/jobs").await;
                let job = rows
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|j| j["id"] == id)
                    .unwrap();
                if job["state"] == "done" || job["state"] == "failed" {
                    return job.clone();
                }
                tokio::time::sleep(Duration::from_millis(35)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(90), wait)
            .await
            .expect("Job did not finish")
    }

    async fn sync(&self) -> Value {
        let task = self.data("POST", "/api/admin/sync", Value::Null, 200).await;
        self.task(task, true).await
    }

    async fn batch(&self, action: &str, id: &str) -> Value {
        self.data(
            "POST",
            "/api/admin/photos/batch",
            json!({"action":action,"ids":[id]}),
            200,
        )
        .await
    }

    async fn page(&self, path: &str) -> String {
        let (_, html) = self.request("GET", path, &[], vec![], 200).await;
        String::from_utf8(html).unwrap()
    }

    async fn compressed_page(&self, path: &str) -> String {
        let (headers, bytes) = self
            .request("GET", path, &[("accept-encoding", "br, gzip")], vec![], 200)
            .await;
        assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers[header::VARY], "accept-encoding");
        let mut html = String::new();
        flate2::read::GzDecoder::new(bytes.as_slice())
            .read_to_string(&mut html)
            .unwrap();
        html
    }

    async fn manifest(&self) -> Value {
        parse_manifest(&self.page("/").await)
    }
}

fn parse_manifest(html: &str) -> Value {
    let raw = html
        .split_once("window.__MANIFEST__=")
        .unwrap()
        .1
        .split_once(";</script>")
        .unwrap()
        .0;
    serde_json::from_str(raw).unwrap()
}

fn credentials() -> Value {
    json!({"email":"owner@example.invalid","password":"correct horse sample","title":"Light & Shade","token":TOKEN})
}

fn image_bytes(root: &Path, metadata: bool) -> Vec<u8> {
    let file = root.join("sample.jpg");
    let img = image::RgbImage::from_fn(224, 120, |x, y| image::Rgb([x as u8, y as u8, 170]));
    img.save(&file).unwrap();
    if metadata {
        assert!(
            Command::new(exiftool())
                .args([
                    "-overwrite_original",
                    "-Make=FUJIFILM",
                    "-Model=X100VI",
                    "-LensModel=23mm",
                    "-Orientation#=6",
                    "-DateTimeOriginal=2024:03:02 06:00:00",
                    "-OffsetTimeOriginal=+08:00",
                    "-GPSLatitude=22.5",
                    "-GPSLatitudeRef=N",
                    "-GPSLongitude=114",
                    "-GPSLongitudeRef=E",
                    "-XMP:Subject=Light"
                ])
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    fs::read(file).unwrap()
}

#[tokio::test]
async fn private_setup_and_sessions() {
    let mut site = Site::new().await;
    let state = site.get("/api/admin/session").await;
    assert_eq!(state["setup"], true);
    assert_eq!(state["passwordLogin"], true);
    assert!(state["oidc"].is_null());
    site.data("POST", "/api/admin/oidc", json!({}), 404).await;
    assert_eq!(site.page("/platform/").await, "studio");
    assert!(site.manifest().await["data"].as_array().unwrap().is_empty());
    site.request("GET", "/api/admin/photos", &[], vec![], 401)
        .await;
    site.request("GET", "/api/admin/events", &[], vec![], 401)
        .await;
    site.request(
        "POST",
        "/api/admin/setup",
        &[("origin", "https://example.invalid")],
        vec![],
        403,
    )
    .await;
    let mut bad = credentials();
    bad["token"] = "wrong".into();
    site.data("POST", "/api/admin/setup", bad, 400).await;
    site.sign_in(true).await;
    site.data(
        "POST",
        "/api/admin/password-login",
        json!({"enabled": false}),
        403,
    )
    .await;
    site.data("POST", "/api/admin/setup", credentials(), 409)
        .await;
    assert_eq!(site.get("/api/admin/session").await["owner"], true);
    let auth = site.get("/api/auth/session").await;
    assert_eq!(auth["user"]["name"], "Light & Shade");
    assert!(!auth.to_string().contains("owner@example"));
    site.data("POST", "/api/auth/sign-out", Value::Null, 200)
        .await;
    assert!(site.get("/api/auth/session").await.is_null());
    site.request("GET", "/api/admin/settings", &[], vec![], 401)
        .await;
    site.sign_in(false).await;
    site.data(
        "POST",
        "/api/admin/password",
        json!({"oldPassword":"correct horse sample","password":"another unique test"}),
        200,
    )
    .await;
    site.request("GET", "/api/admin/settings", &[], vec![], 401)
        .await;
    site.data("POST", "/api/admin/login", credentials(), 401)
        .await;
    site.data(
        "POST",
        "/api/admin/login",
        json!({"email":"owner@example.invalid","password":"another unique test"}),
        200,
    )
    .await;
}

fn oidc(issuer: &str) -> OidcConfig {
    OidcConfig {
        enabled: true,
        name: "Pocket ID".into(),
        issuer: issuer.into(),
        client_id: "kura-client".into(),
        client_secret: Some("local-test-secret".into()),
        subject: Some("owner-subject".into()),
    }
}

#[tokio::test]
async fn oidc_settings_are_private_and_apply_without_restarting() {
    let mut site = Site::new().await;
    let path = "/api/admin/settings/oidc";
    let mut edit = json!({
        "enabled": true, "name": "Pocket ID", "issuer": "https://id.example.org",
        "clientId": "gallery", "clientSecret": "private-test-secret"
    });
    site.data("PUT", path, edit.clone(), 401).await;
    site.sign_in(true).await;
    let initial = site.get("/api/admin/settings").await;
    assert_eq!(initial["oidc"]["enabled"], false);
    assert_eq!(initial["oidc"]["managed"], false);
    assert_eq!(
        initial["oidc"]["callbackUrl"],
        format!("{ORIGIN}/api/admin/oidc/callback")
    );
    let mut invalid = edit.clone();
    invalid["issuer"] = "http://id.example.org".into();
    assert_eq!(
        site.data("PUT", path, invalid, 400).await["error"],
        "invalid_oidc"
    );
    assert!(site.get("/api/admin/session").await["oidc"].is_null());

    site.data("PUT", path, edit.clone(), 204).await;
    let status = site.get("/api/admin/session").await;
    assert_eq!(status["oidc"], "Pocket ID");
    assert!(!status.to_string().contains("id.example.org"));
    assert!(!status.to_string().contains("private-test-secret"));
    let settings = site.get("/api/admin/settings").await;
    assert!(!settings.to_string().contains("private-test-secret"));
    assert!(settings["oidc"].get("clientSecret").is_none());
    assert_eq!(settings["oidc"]["hasSecret"], true);
    assert!(settings["oidc"]["subject"].is_null());

    edit["clientSecret"] = "".into();
    edit["issuer"] = "https://new-id.example.org".into();
    assert_eq!(
        site.data("PUT", path, edit.clone(), 400).await["error"],
        "oidc_secret_required"
    );
    edit["issuer"] = "https://id.example.org".into();
    edit["enabled"] = false.into();
    site.data("PUT", path, edit.clone(), 204).await;
    assert!(site.get("/api/admin/session").await["oidc"].is_null());
    assert_eq!(
        site.get("/api/admin/settings").await["oidc"]["hasSecret"],
        true
    );
    site.data("POST", "/api/admin/oidc", json!({}), 404).await;
    edit["enabled"] = true.into();
    edit["publicClient"] = true.into();
    site.data("PUT", path, edit, 204).await;
    assert_eq!(
        site.get("/api/admin/settings").await["oidc"]["hasSecret"],
        false
    );
}

#[tokio::test]
async fn environment_oidc_settings_override_the_dashboard_and_keep_the_owner_pinned() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.oidc = Some(oidc("https://id.example.org"));
    let mut site = Site::with_config(root, cfg).await;
    site.sign_in(true).await;
    let settings = site.get("/api/admin/settings").await;
    assert_eq!(settings["oidc"]["managed"], true);
    assert_eq!(settings["oidc"]["subject"], "owner-subject");
    assert!(!settings.to_string().contains("local-test-secret"));
    let edit = json!({
        "enabled": false, "name": "Pocket ID", "issuer": "https://id.example.org",
        "clientId": "kura-client"
    });
    assert_eq!(
        site.data("PUT", "/api/admin/settings/oidc", edit, 403)
            .await["error"],
        "oidc_managed"
    );
}

#[tokio::test]
async fn owner_login_policy_requires_an_available_method_and_secure_endpoints() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.password_login = Some(false);
    assert!(
        kura::build(cfg)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("No owner login")
    );
    for issuer in [
        "http://id.example.org",
        "https://id.example.org?invalid",
        "https://user@id.example.org",
    ] {
        let mut cfg = config(root.path());
        cfg.oidc = Some(oidc(issuer));
        assert!(
            kura::build(cfg)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("KURA_OIDC_ISSUER")
        );
    }
    let mut cfg = config(root.path());
    cfg.origin = "http://photos.example.org".into();
    cfg.oidc = Some(oidc("https://id.example.org"));
    assert!(
        kura::build(cfg)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("KURA_ORIGIN")
    );
}

#[tokio::test]
async fn oidc_only_blocks_password_setup_and_requires_the_private_token_before_discovery() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.oidc = Some(oidc("https://id.example.invalid"));
    cfg.password_login = Some(false);
    let site = Site::with_config(root, cfg).await;
    let status = site.get("/api/admin/session").await;
    assert_eq!(status["oidc"], "Pocket ID");
    assert_eq!(status["passwordLogin"], false);
    assert_eq!(status["setup"], true);
    for private in [
        "kura-client",
        "local-test-secret",
        "owner-subject",
        "id.example.invalid",
    ] {
        assert!(!status.to_string().contains(private));
    }
    for path in ["/api/admin/login", "/api/admin/setup"] {
        let result = site.data("POST", path, credentials(), 403).await;
        assert_eq!(result["error"], "password_disabled");
    }
    let mut body = credentials();
    body["token"] = "wrong".into();
    for input in [json!({}), json!({"setup":body})] {
        let result = site.data("POST", "/api/admin/oidc", input, 400).await;
        assert_eq!(result["error"], "bad_token");
    }
    let (headers, _) = site
        .request(
            "GET",
            "/api/admin/oidc/callback?state=unused&code=unused",
            &[],
            vec![],
            303,
        )
        .await;
    assert_eq!(headers[header::LOCATION], "/platform/?oidc=expired");
    assert!(!headers.contains_key(header::SET_COOKIE));
    assert_eq!(site.get("/api/admin/session").await["setup"], true);
}

#[tokio::test]
async fn gallery_sign_in_uses_the_configured_origin() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.github = Some(("test-client".into(), "test-secret".into()));
    cfg.oidc = Some(oidc("https://id.example.invalid"));
    let mut site = Site::with_config(root, cfg).await;
    site.sign_in(true).await;
    site.cookie.clear();

    let providers = site.get("/api/auth/social/providers").await;
    assert_eq!(providers["providers"].as_array().unwrap().len(), 1);
    let provider = &providers["providers"][0];
    assert_eq!(provider["id"], "github");
    let callback = provider["callbackPath"].as_str().unwrap();
    assert_eq!(callback, "/api/auth/callback/github");
    let mut request = json!({
        "provider": "github", "disableRedirect": true,
        "callbackURL": "https://example.invalid/"
    });
    site.data("POST", "/api/auth/social", request.clone(), 400)
        .await;
    request["callbackURL"] = format!("{ORIGIN}/photos/demo?tab=comments").into();
    let (headers, body) = site
        .request(
            "POST",
            "/api/auth/social",
            &[("content-type", "application/json")],
            request.to_string().into_bytes(),
            200,
        )
        .await;
    let response: Value = serde_json::from_slice(&body).unwrap();
    let url = url::Url::parse(response["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("github.com"));
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["client_id"], "test-client");
    assert_eq!(params["redirect_uri"], format!("{ORIGIN}{callback}"));
    let state = &params["state"];
    let cookie = headers[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.starts_with(&format!("kura_oauth={state};")));
    assert!(cookie.contains("HttpOnly"));
    assert!(!url.as_str().contains("test-secret"));
    // Without the browser that initiated the flow, do not attempt a token exchange.
    site.request(
        "GET",
        &format!("{callback}?code=unused&state={state}"),
        &[],
        vec![],
        401,
    )
    .await;
}

#[tokio::test]
async fn homepage_variants_follow_site_changes_and_publications() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let owner = site.compressed_page("/").await;
    assert_eq!(owner, site.page("/").await);
    assert!(owner.contains(r#""useCloud":true"#));
    let cookie = std::mem::take(&mut site.cookie);
    let (a, b) = tokio::join!(site.compressed_page("/"), site.compressed_page("/"));
    assert_eq!(a, b);
    assert!(a.contains(r#""useCloud":false"#));
    assert_eq!(a, site.page("/").await);
    let (headers, plain) = site
        .request("GET", "/", &[("accept-encoding", "gzip;q=0")], vec![], 200)
        .await;
    assert!(!headers.contains_key(header::CONTENT_ENCODING));
    assert_eq!(plain, a.as_bytes());
    let (headers, body) = site.request("HEAD", "/", &[], vec![], 200).await;
    assert_eq!(headers[header::CONTENT_LENGTH], plain.len().to_string());
    assert!(body.is_empty());
    site.cookie = cookie;
    assert_eq!(owner, site.compressed_page("/").await);

    let mut settings = site.get("/api/admin/settings").await;
    settings["site"]["title"] = "New & bright".into();
    settings["site"]["comments"] = false.into();
    site.data("PUT", "/api/admin/settings", settings["site"].take(), 204)
        .await;
    let home = site.compressed_page("/").await;
    assert!(home.contains("New &amp; bright"));
    assert!(home.contains(r#""useCloud":false"#));
    let bytes = image_bytes(site.root.path(), false);
    let job = site.upload("", &[("bay.jpg", &bytes)], 202).await;
    site.task(job, true).await;
    let manifest = site.manifest().await;
    let id = manifest["data"][0]["id"].as_str().unwrap();
    assert!(site.compressed_page("/").await.contains(id));
    let title = r#"Night & <sky> \u003c"#;
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{id}"),
        json!({"title":title,"description":"one\u{2028}two\u{2029}","tags":[]}),
        204,
    )
    .await;
    assert_eq!(site.manifest().await["data"][0]["title"], title);
    let updated = site.compressed_page("/").await;
    assert_eq!(updated, site.page("/").await);
    assert!(updated.contains(r#"one\u2028two\u2029"#));
    let viewer = site.page("/manifest").await;
    assert_eq!(site.compressed_page("/manifest").await, viewer);
    let displayed = parse_manifest(&viewer);
    assert_eq!(
        displayed["data"][0]["title"],
        r#"Night &amp; &lt;sky&gt; \u003c"#
    );
    let detail = format!("/photos/{id}");
    let html = site.page(&detail).await;
    assert!(html.contains("Night &amp; &lt;sky&gt;"));
    assert_eq!(site.compressed_page(&detail).await, html);
    assert!(!site.page("/map").await.contains("&lt;sky&gt;"));
    site.batch("remove", id).await;
    assert!(!site.compressed_page("/").await.contains(id));
    site.batch("restore", id).await;
    assert!(site.compressed_page("/").await.contains(id));
    site.data(
        "PUT",
        "/api/admin/storage",
        json!({"driver":"local","prefix":"other"}),
        204,
    )
    .await;
    assert!(!site.compressed_page("/").await.contains(id));
}

#[tokio::test]
async fn publish_and_serve_afilmory_contract() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), true);
    site.upload("../photos", &[("sample.jpg", &bytes)], 400)
        .await;
    site.upload("", &[("movie.mov", &bytes)], 400).await;
    let created = site
        .upload("Travel/城市", &[("spring.jpg", &bytes)], 202)
        .await;
    site.task(created, true).await;
    let manifest = site.manifest().await;
    assert_eq!(manifest["version"], "v10");
    assert_eq!(manifest["cameras"][0]["displayName"], "FUJIFILM X100VI");
    assert_eq!(manifest["lenses"][0]["displayName"], "23mm");
    let p = &manifest["data"][0];
    let id = p["id"].as_str().unwrap();
    assert_eq!(p["width"], 120);
    assert_eq!(p["height"], 224);
    assert_eq!(p["dateTaken"], "2024-03-01T22:00:00Z");
    assert_eq!(p["location"]["latitude"], 22.5);
    assert_eq!(p["location"]["longitude"], 114.0);
    assert!(p["tags"].as_array().unwrap().contains(&json!("城市")));
    assert!(p["tags"].as_array().unwrap().contains(&json!("Color")));
    assert_eq!(p["keywords"][0], "Light");
    assert!(p["exif"].get("SourceFile").is_none());
    assert!(p.get("video").is_none());
    assert!(
        !hex::decode(p["thumbHash"].as_str().unwrap())
            .unwrap()
            .is_empty()
    );
    let source = p["originalUrl"].as_str().unwrap();
    let (_, original) = site.request("GET", source, &[], vec![], 200).await;
    assert_eq!(original, bytes);
    let (headers, part) = site
        .request("GET", source, &[("range", "bytes=7-23")], vec![], 206)
        .await;
    assert_eq!(
        headers[header::CONTENT_RANGE],
        format!("bytes 7-23/{}", bytes.len())
    );
    assert_eq!(part, bytes[7..=23]);
    site.request("GET", source, &[("range", "bytes=99999999-")], vec![], 416)
        .await;
    let thumb = p["thumbnailUrl"].as_str().unwrap();
    let derivative = |dir: &str, url: &str| {
        let rev = url.split_once("?v=").unwrap().1;
        site.root
            .path()
            .join(format!("photos/.kura/{dir}/{rev}.jpg"))
    };
    let original_thumb = derivative("thumbnails", thumb);
    let original_card = derivative("previews", thumb);
    assert!(original_thumb.is_file() && original_card.is_file());
    assert_eq!(
        fs::read_dir(site.root.path().join("data/cache"))
            .unwrap()
            .count(),
        0
    );
    let (headers, preview) = site.request("GET", thumb, &[], vec![], 200).await;
    let resized = image::load_from_memory(&preview).unwrap();
    assert_eq!((resized.width(), resized.height()), (120, 224));
    site.request(
        "GET",
        thumb,
        &[("if-none-match", headers[header::ETAG].to_str().unwrap())],
        vec![],
        304,
    )
    .await;
    let (_, card) = site
        .request("GET", &format!("/og/{id}"), &[], vec![], 200)
        .await;
    let image = image::load_from_memory(&card).unwrap();
    assert_eq!((image.width(), image.height()), (1200, 628));
    assert!(
        site.page(&format!("/photos/{id}"))
            .await
            .contains("og:image")
    );
    let feed = site.page("/feed.xml").await;
    assert!(feed.contains(id));
    assert!(feed.contains("<pubDate>Fri, 1 Mar 2024 22:00:00 +0000</pubDate>"));
    assert!(site.page("/sitemap.xml").await.contains(id));
    assert!(site.page("/share/iframe?tag=Color").await.contains(id));
    assert!(site.page("/map").await.contains("window.__SITE_CONFIG__"));
    let query=site.get("/api/admin/photos?search=spring&tag=Color&camera=X100VI&lens=23mm&from=2024-03-01&to=2024-03-02").await;
    assert_eq!(query["items"][0]["id"], id);
    let edit =
        json!({"title":"</script><img src=x>","description":"New & updated","tags":["First"]});
    site.data("PATCH", &format!("{STUDIO}photos/{id}"), edit, 204)
        .await;
    assert!(!site.page("/").await.contains("</script><img"));
    site.data(
        "POST",
        "/api/admin/photos/batch",
        json!({"ids":[id],"action":"addTags","tags":["Next"]}),
        200,
    )
    .await;
    site.task(site.batch("rebuild", id).await, true).await;
    let updated = site.manifest().await;
    assert_eq!(updated["data"][0]["title"], "</script><img src=x>");
    assert_eq!(updated["data"][0]["tags"], json!(["First", "Next"]));
    assert_ne!(updated["data"][0]["thumbnailUrl"], thumb);
    let replacement = derivative(
        "thumbnails",
        updated["data"][0]["thumbnailUrl"].as_str().unwrap(),
    );
    let card = derivative(
        "previews",
        updated["data"][0]["thumbnailUrl"].as_str().unwrap(),
    );
    assert!(!original_thumb.exists() && !original_card.exists());
    assert!(replacement.is_file() && card.is_file());
    assert_eq!(site.sync().await["total"], 0);
    site.batch("remove", id).await;
    site.request("GET", source, &[], vec![], 404).await;
    site.request(
        "GET",
        &format!("/api/admin/photos/{id}/thumb"),
        &[],
        vec![],
        200,
    )
    .await;
    assert_eq!(site.sync().await["total"], 0);
    assert_eq!(site.get("/api/admin/summary").await["removed"], 1);
    site.batch("restore", id).await;
    assert_eq!(site.manifest().await["data"][0]["id"], id);
    site.batch("remove", id).await;
    site.task(site.batch("delete", id).await, true).await;
    assert!(!replacement.exists() && !card.exists());
    assert!(
        !site
            .root
            .path()
            .join("photos/Travel/城市/spring.jpg")
            .exists()
    );
    assert!(site.manifest().await["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn pagination_batch_edits_and_snapshot_reload_agree() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), true);
    let job = site.upload("", &[("seed.jpg", &bytes)], 202).await;
    site.task(job, true).await;

    // Fill more than one SQL batch without decoding hundreds of identical
    // images. The dates and insertion times intentionally tie.
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    sqlx::query(
        "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<130)
         INSERT INTO photos(id,source,key,stamp,item,created_at,views)
         SELECT printf('%032x',n),source,printf('image-%03d.jpg',n),stamp,
            json_set(item,'$.id',printf('%032x',n),'$.s3Key',printf('image-%03d.jpg',n)),
            created_at,n FROM photos CROSS JOIN seq WHERE key='seed.jpg'",
    )
    .execute(&db)
    .await
    .unwrap();
    db.close().await;
    let reload = json!({"driver":"local"});
    site.data("PUT", "/api/admin/storage", reload.clone(), 204)
        .await;
    let ids: Vec<_> = (1..=130).map(|n| format!("{n:032x}")).collect();
    let first = site.get("/api/admin/photos?sort=taken&limit=100").await;
    assert_eq!(first["more"], true);
    assert_eq!(first["items"][0]["id"], ids[129]);
    let last = site
        .get("/api/admin/photos?sort=taken&limit=100&offset=100")
        .await;
    assert_eq!(last["more"], false);
    assert_eq!(last["items"][0]["id"], ids[29]);
    assert_eq!(last["items"].as_array().unwrap().len(), 31);
    assert_eq!(
        site.get("/api/admin/photos?sort=name&limit=1").await["items"][0]["id"],
        ids[0]
    );
    assert_eq!(
        site.get("/api/admin/photos?sort=views&limit=1").await["items"][0]["views"],
        130
    );

    let edit = json!({"title":"Winter wind","description":"Lakeside","tags":["Blue"]});
    site.data("PATCH", &format!("{STUDIO}photos/{}", ids[0]), edit, 204)
        .await;
    let batch = "/api/admin/photos/batch";
    site.data(
        "POST",
        batch,
        json!({"action":"addTags","ids":ids,"tags":["Sun","Sun","湖"]}),
        200,
    )
    .await;
    site.data(
        "POST",
        batch,
        json!({"action":"removeTags","ids":ids,"tags":["Sun"]}),
        200,
    )
    .await;
    let filtered = site
        .get("/api/admin/photos?search=LAKESIDE&tag=Blue&camera=X100VI&lens=23mm")
        .await;
    assert_eq!(filtered["items"][0]["title"], "Winter wind");
    assert_eq!(filtered["items"][0]["tags"], json!(["Blue", "湖"]));
    assert_eq!(
        site.get("/api/admin/photos?search=wind").await["items"][0]["id"],
        ids[0]
    );
    let before = site.manifest().await;
    let photos = before["data"].as_array().unwrap();
    assert_eq!(photos[0]["id"], ids[129]);
    assert_eq!(photos[0]["tags"], json!(["Light", "湖"]));
    assert_eq!(photos[129]["tags"], json!(["Blue", "湖"]));
    let summary = site.get("/api/admin/summary").await;
    assert_eq!(summary["visible"], 131);
    assert_eq!(summary["size"], bytes.len() * 131);
    assert_eq!(summary["tags"], json!(["Blue", "Color", "Light", "湖"]));
    assert_eq!(summary["cameras"], json!(["X100VI"]));
    assert_eq!(summary["lenses"], json!(["23mm"]));
    assert_eq!(summary["views"], 130 * 131 / 2);

    site.data(
        "POST",
        batch,
        json!({"action":"remove","ids":[ids[0],"unknown"]}),
        404,
    )
    .await;
    assert_eq!(site.manifest().await, before);
    site.batch("remove", &ids[0]).await;
    let summary = site.get("/api/admin/summary").await;
    assert_eq!(summary["visible"], 130);
    assert_eq!(summary["removed"], 1);
    assert_eq!(summary["size"], bytes.len() * 130);
    assert_eq!(summary["tags"], json!(["Color", "Light", "湖"]));
    let incremental = site.manifest().await;
    site.data("PUT", "/api/admin/storage", reload, 204).await;
    assert_eq!(site.manifest().await, incremental);
    assert_eq!(site.get("/api/admin/summary").await, summary);
}

#[tokio::test]
async fn social_contract_and_moderation() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let created = site.upload("", &[("park.jpg", &bytes)], 202).await;
    site.task(created, true).await;
    let manifest = site.manifest().await;
    let id = manifest["data"][0]["id"].as_str().unwrap();
    let comment = json!({"photoId":id,"content":"A lovely morning"});
    let cookie = std::mem::take(&mut site.cookie);
    site.data("POST", "/api/comments", comment.clone(), 401)
        .await;
    site.data("POST", "/api/act/views", json!({"refKey":id}), 204)
        .await;
    site.data(
        "POST",
        "/api/reactions/add",
        json!({"refKey":id,"reaction":"👍","count":7}),
        204,
    )
    .await;
    site.data(
        "POST",
        "/api/reactions/add",
        json!({"refKey":id,"reaction":"🔥","count":0}),
        400,
    )
    .await;
    assert_eq!(
        site.get(&format!("/api/reactions?refKey={id}")).await,
        json!({"data":{"view":1,"reactions":{"👍":7}}})
    );
    site.cookie = cookie;
    let created = site.data("POST", "/api/comments", comment, 200).await;
    assert!(!created.to_string().contains("owner@example"));
    let parent = &created["comments"][0];
    assert_eq!(parent["status"], "approved");
    let time = parent["createdAt"].as_str().unwrap();
    assert_eq!(
        time,
        format!("{:.3}", time.parse::<jiff::Timestamp>().unwrap())
    );
    let parent = parent["id"].as_str().unwrap();
    let reply = site
        .data(
            "POST",
            "/api/comments",
            json!({"photoId":id,"parentId":parent,"content":"Thank you!"}),
            200,
        )
        .await;
    assert_eq!(reply["relations"][parent]["content"], "A lovely morning");
    let uri = format!("/api/comments/{parent}/reactions");
    let liked = site
        .data("POST", &uri, json!({"reaction":"like"}), 200)
        .await;
    assert_eq!(liked["item"]["viewerReactions"], json!(["like"]));
    assert_eq!(liked["item"]["reactionCounts"]["like"], 1);
    let unliked = site
        .data("POST", &uri, json!({"reaction":"like"}), 200)
        .await;
    assert_eq!(unliked["item"]["reactionCounts"]["like"], 0);
    let feed = format!("/api/comments?photoId={id}&limit=1");
    let page = site.get(&feed).await;
    let next = page["nextCursor"].as_str().unwrap();
    let second = site.get(&format!("{feed}&cursor={next}")).await;
    assert_eq!(second["comments"][0]["id"], parent);
    assert_eq!(
        site.get(&format!("/api/comments/count?photoId={id}")).await["count"],
        2
    );
    site.request(
        "DELETE",
        &format!("/api/admin/comments/{parent}"),
        &[],
        vec![],
        204,
    )
    .await;
    let moderated = site.get("/api/admin/comments").await;
    assert!(moderated["comments"][0]["parentId"].is_null());
    let mut settings = site.get("/api/admin/settings").await;
    settings["site"]["comments"] = false.into();
    site.data("PUT", "/api/admin/settings", settings["site"].take(), 204)
        .await;
    site.request("GET", &feed, &[], vec![], 404).await;
    site.data(
        "POST",
        "/api/comments",
        json!({"photoId":id,"content":"closed"}),
        404,
    )
    .await;
}

#[tokio::test]
async fn sync_tracks_changes_without_overwriting_and_isolates_libraries() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let path = site.root.path().join("photos/年/旅行");
    fs::create_dir_all(&path).unwrap();
    let original = path.join("2025-10-03_view.jpg");
    fs::write(&original, &bytes).unwrap();
    fs::write(path.join(".ignored.jpg"), &bytes).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(site.root.path().join("photos"), path.join("loop")).unwrap();
        std::os::unix::fs::symlink(
            site.root.path().join("sample.jpg"),
            path.join("outside.jpg"),
        )
        .unwrap();
    }
    assert_eq!(site.sync().await["done"], 1);
    let manifest = site.manifest().await;
    let original_item = &manifest["data"][0];
    assert_eq!(original_item["dateTaken"], "2025-10-03T00:00:00Z");
    let id = original_item["id"].as_str().unwrap();
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{id}"),
        json!({"title":"Manual title","tags":["Edited"],"description":"Notes"}),
        204,
    )
    .await;
    assert_eq!(site.sync().await["total"], 0);
    fs::remove_file(&original).unwrap();
    site.sync().await;
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
    assert_eq!(site.manifest().await["data"], json!([]));
    let changed = image_bytes(site.root.path(), true);
    fs::write(&original, &changed).unwrap();
    assert_eq!(site.sync().await["done"], 1);
    let p = &site.manifest().await["data"][0];
    assert_eq!(p["id"], id);
    assert_eq!(p["title"], "Manual title");
    assert_eq!(p["tags"], json!(["Edited"]));
    assert_eq!(p["width"], 120);
    let conflict = site
        .upload("年/旅行", &[("2025-10-03_view.jpg", &bytes)], 202)
        .await;
    let failure = site.task(conflict, false).await;
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .starts_with("duplicate")
    );
    assert_eq!(fs::read(&original).unwrap(), changed);
    site.request(
        "DELETE",
        &format!("{STUDIO}jobs/{}", failure["id"].as_str().unwrap()),
        &[],
        vec![],
        204,
    )
    .await;
    site.data(
        "PUT",
        "/api/admin/storage",
        json!({"driver":"local","prefix":"separate"}),
        204,
    )
    .await;
    assert_eq!(site.manifest().await["data"], json!([]));
    site.request(
        "GET",
        original_item["thumbnailUrl"].as_str().unwrap(),
        &[],
        vec![],
        404,
    )
    .await;
    site.data("PUT", "/api/admin/storage", json!({"driver":"local"}), 204)
        .await;
    assert_eq!(site.manifest().await["data"][0]["id"], id);
    let invalid = site
        .upload("", &[("invalid.jpg", b"not a jpeg")], 202)
        .await;
    let failure = site.task(invalid, false).await;
    assert_eq!(failure["kind"], "process");
    assert_eq!(
        fs::read(site.root.path().join("photos/invalid.jpg")).unwrap(),
        b"not a jpeg"
    );
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{}/retry", failure["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    site.task(retry, false).await;
}

#[tokio::test]
async fn sync_preserves_order_and_skips_failed_preparations() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let photos = site.root.path().join("photos");
    fs::write(photos.join("2025-04-01_a.jpg"), &bytes).unwrap();
    let broken = photos.join("2025-04-01_b.jpg");
    fs::write(&broken, b"not a jpeg").unwrap();
    fs::write(photos.join("2025-04-01_c.jpg"), &bytes).unwrap();
    let job = site.data("POST", "/api/admin/sync", Value::Null, 200).await;
    let failure = site.task(job, false).await;
    assert_eq!(failure["done"], 3);
    assert_eq!(failure["failed"], 1);
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .ends_with("2025-04-01_b.jpg")
    );
    let before = site.manifest().await;
    assert_eq!(before["data"].as_array().unwrap().len(), 2);
    assert_eq!(before["data"][0]["s3Key"], "2025-04-01_c.jpg");
    assert_eq!(before["data"][1]["s3Key"], "2025-04-01_a.jpg");

    fs::write(&broken, &bytes).unwrap();
    assert_eq!(site.sync().await["total"], 1);
    let after = site.manifest().await;
    assert_eq!(after["data"][0]["s3Key"], "2025-04-01_b.jpg");
    assert_eq!(after["data"][1], before["data"][0]);
    assert_eq!(after["data"][2], before["data"][1]);
}

#[tokio::test]
async fn interrupted_job_survives_restart() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let file = site.root.path().join("photos/after-restart.jpg");
    fs::write(file, &bytes).unwrap();
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    let source = site.upload("", &[("first.jpg", &bytes)], 202).await;
    site.task(source, true).await;
    // Recreate the durable state left by a process exit between claim and publication.
    sqlx::query("INSERT INTO jobs(id,source,kind,state,payload) SELECT 'testjob',source,'sync','running','{\"kind\":\"sync\"}' FROM photos LIMIT 1")
        .execute(&db).await.unwrap();
    db.close().await;
    let Site {
        root,
        router,
        _service,
        cookie,
    } = site;
    drop(router);
    drop(_service);
    tokio::task::yield_now().await;
    let mut reopened = Site::open(root).await;
    reopened.cookie = cookie;
    reopened.task(json!({"id":"testjob"}), true).await;
    assert_eq!(reopened.get("/api/admin/summary").await["visible"], 2);
}

#[cfg(unix)]
#[tokio::test]
async fn stores_new_originals_while_processing_is_blocked() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    let wrapper = root.path().join("exif-wrapper");
    let tool = cfg.exiftool.clone();
    if tool.is_file() {
        symlink(tool.canonicalize().unwrap(), root.path().join("real-tool")).unwrap();
    }
    fs::write(
        &wrapper,
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" != "-ver" ]; then
    touch "$dir/started"
    i=0
    while [ ! -f "$dir/resume" ] && [ "$i" -lt 200 ]; do
        sleep 0.05
        i=$((i + 1))
    done
fi
if [ -x "$dir/real-tool" ]; then exec "$dir/real-tool" "$@"; fi
exec exiftool "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    cfg.exiftool = wrapper;
    let mut site = Site::with_config(root, cfg).await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let a = site.upload("", &[("first.png", image)], 202).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !site.root.path().join("started").exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let b = site.upload("", &[("second.png", image)], 202).await;
    let second = tokio::time::timeout(
        Duration::from_secs(4),
        site.wait_for_job(b["id"].as_str().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(second["state"], "done");
    assert_eq!(
        fs::read(site.root.path().join("photos/second.png")).unwrap(),
        image
    );
    assert!(site.manifest().await["data"].as_array().unwrap().is_empty());
    fs::write(site.root.path().join("resume"), "").unwrap();
    site.task(a, true).await;
    site.task(b, true).await;
    assert_eq!(site.manifest().await["data"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn derivative_failure_keeps_the_original_and_retries_after_restart() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let root = site.root.path();
    let image = include_bytes!("fixtures/stripes.png");
    let managed = root.join("photos/.kura");
    fs::create_dir_all(&managed).unwrap();
    // Block just the sharing card write, after the thumbnail has succeeded.
    let blocked = managed.join("previews");
    fs::write(&blocked, b"not a directory").unwrap();
    let upload = site.upload("", &[("photo.png", image)], 202).await;
    let id = upload["id"].as_str().unwrap();
    let job = site.task(upload.clone(), false).await;
    assert_eq!(job["kind"], "process");
    assert_eq!(job["uploadId"], id);
    assert_eq!(site.wait_for_job(id).await["state"], "done");
    assert_eq!(fs::read(root.join("photos/photo.png")).unwrap(), image);
    assert_eq!(fs::read_dir(managed.join("thumbnails")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(managed.join("uploads")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(root.join("data/staging")).unwrap().count(), 0);
    assert_eq!(
        site.get(&format!("{STUDIO}jobs/{id}/files")).await[0]["state"],
        "done"
    );
    let processing = job["id"].as_str().unwrap();
    let details = format!("{STUDIO}jobs/{processing}/files");
    let progress = format!("{STUDIO}uploads/{id}");
    assert_eq!(site.get(&details).await[0]["state"], "failed");
    assert_eq!(
        site.get(&progress).await["pending"]["0"]["jobId"],
        processing
    );
    fs::remove_file(blocked).unwrap();
    assert_eq!(
        site.sync().await["total"],
        0,
        "A scan cannot take over unfinished processing"
    );
    let Site {
        root,
        router,
        _service,
        cookie,
    } = site;
    drop(router);
    drop(_service);
    tokio::task::yield_now().await;
    let mut reopened = Site::open(root).await;
    reopened.cookie = cookie;
    assert_eq!(reopened.get(&details).await[0]["key"], "photo.png");
    let retry = reopened
        .data(
            "POST",
            &format!("{STUDIO}jobs/{processing}/retry"),
            Value::Null,
            200,
        )
        .await;
    reopened.task(retry, true).await;
    assert_eq!(
        reopened.get(&progress).await,
        json!({"state":"done","pending":{}})
    );
    assert_eq!(reopened.get(&details).await[0]["state"], "done");
    assert_eq!(
        reopened.manifest().await["data"][0]["tags"],
        json!(["Color"])
    );
    assert!(managed.join("previews").is_dir());
}

#[tokio::test]
async fn legacy_upload_and_cached_previews_survive_upgrade() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let job = uuid::Uuid::new_v4().simple().to_string();
    let pending = data.join("staging").join(&job);
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("3"), include_bytes!("fixtures/stripes.png")).unwrap();
    let db = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(data.join("kura.db"))
            .create_if_missing(true),
    )
    .await
    .unwrap();
    let mut before = sqlx::migrate!();
    before.migrations.to_mut().retain(|m| m.version < 5);
    before.run(&db).await.unwrap();
    let source = hex::encode(Sha256::digest(br#"["local","","",""]"#));
    let payload =
        json!({"kind":"upload","files":[{"index":3,"key":"old.png","video":null}],"tags":["Old"]});
    sqlx::query("INSERT INTO jobs(id,source,kind,state,total,failed,payload) VALUES(?,?,'upload','failed',1,1,?)")
        .bind(&job).bind(source).bind(payload.to_string()).execute(&db).await.unwrap();
    db.close().await;
    let mut site = Site::open(root).await;
    site.sign_in(true).await;
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{job}/retry"),
            Value::Null,
            200,
        )
        .await;
    site.task(retry, true).await;
    assert!(!pending.exists());
    let photo = &site.manifest().await["data"][0];
    assert_eq!(photo["tags"], json!(["Old"]));
    let rev = photo["thumbnailUrl"]
        .as_str()
        .unwrap()
        .split_once("?v=")
        .unwrap()
        .1;
    let legacy = data.join("cache").join(rev);
    fs::create_dir_all(&legacy).unwrap();
    for (folder, name, url) in [
        ("thumbnails", "thumb.jpg", "thumbnailUrl"),
        ("previews", "og.jpg", "ogImageUrl"),
    ] {
        let stored = site
            .root
            .path()
            .join(format!("photos/.kura/{folder}/{rev}.jpg"));
        let bytes = fs::read(&stored).unwrap();
        fs::rename(stored, legacy.join(name)).unwrap();
        assert_eq!(
            site.request("GET", photo[url].as_str().unwrap(), &[], vec![], 200)
                .await
                .1,
            bytes
        );
    }
    site.task(
        site.batch("rebuild", photo["id"].as_str().unwrap()).await,
        true,
    )
    .await;
    assert!(!legacy.exists());
    assert_eq!(
        fs::read_dir(site.root.path().join("photos/.kura/thumbnails"))
            .unwrap()
            .count(),
        1
    );
}

#[tokio::test]
async fn recovers_stored_batch_and_cleans_only_owned_abandoned_objects() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let photo = include_bytes!("fixtures/stripes.png");
    let library = site.root.path().join("photos");
    let incoming = library.join(".kura/uploads");
    let thumbs = library.join(".kura/thumbnails");
    // This unfinished transfer and its incoming object must survive recovery.
    fs::write(library.join("conflict.png"), b"different").unwrap();
    let failed = site.upload("", &[("conflict.png", photo)], 202).await;
    site.task(failed.clone(), false).await;
    let retry = failed["id"].as_str().unwrap();
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    let source: String = sqlx::query_scalar("SELECT source FROM jobs WHERE id=?")
        .bind(retry)
        .fetch_one(&db)
        .await
        .unwrap();
    let batch = uuid::Uuid::new_v4().simple().to_string();
    let abandoned = uuid::Uuid::new_v4().simple().to_string();
    let unknown = uuid::Uuid::new_v4().simple().to_string();
    // Simulate a stop after the original was stored but before scheduling.
    fs::write(library.join("stored.png"), photo).unwrap();
    sqlx::query(
        "INSERT INTO jobs(id,source,kind,state,payload,total) VALUES(?,?,'upload','running',?,1)",
    )
    .bind(&batch)
    .bind(&source)
    .bind(json!({"kind":"upload","tags":["Recovered"]}).to_string())
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO job_files(job_id,idx,key,state) VALUES(?,0,'stored.png','stored')")
        .bind(&batch)
        .execute(&db)
        .await
        .unwrap();
    for id in [&abandoned, &batch] {
        fs::write(incoming.join(format!("{id}-0")), photo).unwrap();
        sqlx::query("INSERT INTO incoming_files(source,batch,idx) VALUES(?,?,0)")
            .bind(&source)
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
    }
    fs::create_dir_all(&thumbs).unwrap();
    fs::write(thumbs.join(format!("{abandoned}.jpg")), b"orphan").unwrap();
    fs::write(thumbs.join(format!("{unknown}.jpg")), b"unrelated").unwrap();
    sqlx::query("INSERT INTO preview_revisions(source,revision) VALUES(?,?)")
        .bind(&source)
        .bind(&abandoned)
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    let Site {
        root,
        router,
        _service,
        cookie,
    } = site;
    drop(router);
    drop(_service);
    tokio::task::yield_now().await;
    let mut reopened = Site::open(root).await;
    reopened.cookie = cookie;
    let processed = reopened.task(json!({"id":batch}), true).await;
    assert_eq!(processed["uploadId"], batch);
    assert_eq!(reopened.wait_for_job(&batch).await["done"], 1);
    assert_eq!(
        reopened.manifest().await["data"][0]["tags"],
        json!(["Recovered"])
    );
    assert!(!thumbs.join(format!("{abandoned}.jpg")).exists());
    assert!(thumbs.join(format!("{unknown}.jpg")).exists());
    assert_eq!(fs::read_dir(&incoming).unwrap().count(), 1);
    assert!(incoming.join(format!("{retry}-0")).is_file());
    reopened
        .request("DELETE", &format!("{STUDIO}jobs/{retry}"), &[], vec![], 204)
        .await;
    assert_eq!(fs::read_dir(&incoming).unwrap().count(), 0);
    assert_eq!(
        fs::read(library.join("conflict.png")).unwrap(),
        b"different"
    );
}

const QUICKTIME_HEADER: &[u8] =
    b"\x00\x00\x00\x20ftypqt  \x00\x00\x02\x00qt  \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";

#[tokio::test]
async fn sync_waits_for_both_members_of_an_interrupted_live_photo() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let movie = QUICKTIME_HEADER;
    let photos = site.root.path().join("photos");
    // Simulate a retry after the image was committed, with the video path
    // occupied by a different object.
    fs::write(photos.join("pair.jpg"), &bytes).unwrap();
    fs::write(photos.join("pair.mov"), b"occupied").unwrap();
    let request = site
        .upload("", &[("pair.jpg", &bytes), ("pair.mov", movie)], 202)
        .await;
    let job = site.task(request, false).await;
    assert_eq!(job["kind"], "upload");
    fs::remove_file(photos.join("pair.mov")).unwrap();
    assert_eq!(site.sync().await["total"], 0);
    assert_eq!(site.manifest().await["data"], json!([]));

    let id = job["id"].as_str().unwrap();
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{id}/retry"),
            Value::Null,
            200,
        )
        .await;
    site.task(retry, true).await;
    let manifest = site.manifest().await;
    assert_eq!(manifest["data"][0]["video"]["type"], "live-photo");
    assert_eq!(fs::read(photos.join("pair.mov")).unwrap(), movie);
}

#[tokio::test]
async fn companion_video_uses_byte_ranges() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let movie = QUICKTIME_HEADER;
    let job = site
        .upload("", &[("live.MOV", movie), ("live.JPG", &bytes)], 202)
        .await;
    site.task(job, true).await;
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    assert_eq!(p["video"]["type"], "live-photo");
    let path = p["video"]["videoUrl"].as_str().unwrap();
    let (headers, part) = site
        .request("GET", path, &[("range", "bytes=-8")], vec![], 206)
        .await;
    assert_eq!(headers[header::CONTENT_TYPE], "video/quicktime");
    assert_eq!(part, movie[movie.len() - 8..]);
    assert_eq!(site.sync().await["total"], 0);
    site.batch("remove", p["id"].as_str().unwrap()).await;
    site.task(site.batch("delete", p["id"].as_str().unwrap()).await, true)
        .await;
    assert!(!site.root.path().join("photos/live.MOV").exists());
}

#[tokio::test]
#[ignore = "Needs a disposable local S3 emulator on KURA_TEST_S3_ENDPOINT"]
async fn s3_library() {
    let endpoint = std::env::var("KURA_TEST_S3_ENDPOINT").expect("set KURA_TEST_S3_ENDPOINT");
    let url = url::Url::parse(&endpoint).unwrap();
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "localhost")));
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let cfg = json!({"driver":"s3","bucket":"kura-test","region":"us-east-1","prefix":uuid::Uuid::new_v4().simple().to_string(),
        "endpoint":endpoint,"accessKey":"local","secretKey":"local-test-secret"});
    site.data("POST", "/api/admin/storage/test", cfg.clone(), 204)
        .await;
    site.data("PUT", "/api/admin/storage", cfg.clone(), 204)
        .await;
    let store = opendal::Operator::new(
        opendal::services::S3::default()
            .endpoint(&endpoint)
            .bucket("kura-test")
            .region("us-east-1")
            .root(cfg["prefix"].as_str().unwrap())
            .access_key_id("local")
            .secret_access_key("local-test-secret")
            .disable_config_load()
            .disable_ec2_metadata(),
    )
    .unwrap();
    let settings = site.get("/api/admin/settings").await;
    assert!(!settings.to_string().contains("local-test-secret"));
    let mut changed = settings["storage"].clone();
    changed["endpoint"] = "http://localhost:3333".into();
    site.data("POST", "/api/admin/storage/test", changed, 400)
        .await;
    let mut bytes = image_bytes(site.root.path(), true);
    // Larger than a single default S3 multipart chunk.
    bytes.resize(12 * 1024 * 1024, 0);
    let upload = site.upload("旅行 Test", &[("city.jpg", &bytes)], 202).await;
    site.task(upload, true).await;
    assert_eq!(site.sync().await["total"], 0);
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    let rev = p["thumbnailUrl"]
        .as_str()
        .unwrap()
        .split_once("?v=")
        .unwrap()
        .1;
    for (dir, url) in [("thumbnails", "thumbnailUrl"), ("previews", "ogImageUrl")] {
        let key = format!(".kura/{dir}/{rev}.jpg");
        let stored = store.read(&key).await.unwrap().to_bytes();
        let (_, served) = site
            .request("GET", p[url].as_str().unwrap(), &[], vec![], 200)
            .await;
        assert_eq!(served, stored);
        assert_eq!(
            image::guess_format(&stored).unwrap(),
            image::ImageFormat::Jpeg
        );
    }
    assert!(store.list(".kura/uploads/").await.unwrap().is_empty());
    assert!(!site.root.path().join("photos/.kura").exists());
    assert!(!site.root.path().join("photos/旅行 Test").exists());
    for dir in ["data/cache", "data/staging", "photos/.kura-tmp"] {
        assert_eq!(fs::read_dir(site.root.path().join(dir)).unwrap().count(), 0);
    }
    let (_, range) = site
        .request(
            "GET",
            p["originalUrl"].as_str().unwrap(),
            &[("range", "bytes=0-79")],
            vec![],
            206,
        )
        .await;
    assert_eq!(range, bytes[..80]);
    let id = p["id"].as_str().unwrap();
    site.task(site.batch("rebuild", id).await, true).await;
    for dir in ["thumbnails", "previews"] {
        assert!(
            !store
                .exists(&format!(".kura/{dir}/{rev}.jpg"))
                .await
                .unwrap()
        );
    }
    site.batch("remove", id).await;
    site.task(site.batch("delete", id).await, true).await;
    site.sync().await;
    assert_eq!(site.manifest().await["data"], json!([]));
    assert!(
        store
            .list_with("")
            .recursive(true)
            .await
            .unwrap()
            .is_empty()
    );

    let upload = site.upload("", &[("damaged.jpg", b"damaged")], 202).await;
    let uploaded = site.wait_for_job(upload["id"].as_str().unwrap()).await;
    assert_eq!(uploaded["state"], "done");
    let failed = site.task(upload, false).await;
    assert_eq!(failed["kind"], "process");
    assert_eq!(
        store.read("damaged.jpg").await.unwrap().to_bytes().as_ref(),
        b"damaged"
    );
    assert!(store.list(".kura/uploads/").await.unwrap().is_empty());
    assert_eq!(
        fs::read_dir(site.root.path().join("data/staging"))
            .unwrap()
            .count(),
        0
    );
    store.write("damaged.jpg", bytes).await.unwrap();
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{}/retry", failed["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    site.task(retry, true).await;
    assert_eq!(site.manifest().await["data"][0]["s3Key"], "damaged.jpg");
}

#[tokio::test]
async fn restore_and_delete_recheck_external_changes() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let filepath = site.root.path().join("photos/river.jpg");
    fs::write(&filepath, &bytes).unwrap();
    site.sync().await;
    let manifest = site.manifest().await;
    let id = manifest["data"][0]["id"].as_str().unwrap();
    site.batch("remove", id).await;
    let modified = image_bytes(site.root.path(), true);
    fs::write(&filepath, &modified).unwrap();
    let job = site.task(site.batch("delete", id).await, false).await;
    assert!(job["message"].as_str().unwrap().starts_with("changed"));
    assert_eq!(fs::read(&filepath).unwrap(), modified);
    assert_eq!(site.batch("restore", id).await["needsSync"], 1);
    assert_eq!(site.manifest().await["data"], json!([]));
    site.sync().await;
    assert_eq!(site.manifest().await["data"][0]["width"], 120);
    let retry = format!("/api/admin/jobs/{}/retry", job["id"].as_str().unwrap());
    let task = site.data("POST", &retry, Value::Null, 200).await;
    let job = site.task(task, false).await;
    assert!(job["message"].as_str().unwrap().starts_with("published"));
    assert_eq!(fs::read(&filepath).unwrap(), modified);
    site.batch("remove", id).await;
    fs::remove_file(&filepath).unwrap();
    assert_eq!(site.batch("restore", id).await["needsSync"], 1);
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
}

#[tokio::test]
async fn failed_batch_retries_only_unfinished_photos() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let conflict = site.root.path().join("photos/two.jpg");
    fs::write(&conflict, b"existing").unwrap();
    let request = site
        .upload(
            "",
            &[
                ("one.jpg", &bytes),
                ("two.jpg", &bytes),
                ("three.jpg", &bytes),
            ],
            202,
        )
        .await;
    let job = site.task(request, false).await;
    assert_eq!(job["total"], 3);
    assert_eq!(job["failed"], 1);
    let id = job["id"].as_str().unwrap();
    let status = format!("{STUDIO}uploads/{id}");
    assert_eq!(
        site.get(&status).await,
        json!({"state":"failed","pending":{"1":{"state":"failed","phase":"upload","jobId":id,"error":"duplicate"}}})
    );
    let staging = site.root.path().join("photos/.kura/uploads");
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
    assert!(staging.join(format!("{id}-1")).is_file());
    assert_eq!(
        fs::read_dir(site.root.path().join("data/staging"))
            .unwrap()
            .count(),
        0
    );
    let before = site.manifest().await;
    assert_eq!(before["data"][0]["s3Key"], "three.jpg");
    assert_eq!(before["data"][1]["s3Key"], "one.jpg");
    let untouched = &before["data"][0];
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{}", untouched["id"].as_str().unwrap()),
        json!({"title":"New","tags":[],"description":""}),
        204,
    )
    .await;
    fs::remove_file(&conflict).unwrap();
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{id}/retry"),
            Value::Null,
            200,
        )
        .await;
    let result = site.task(retry, true).await;
    assert_eq!(result["total"], 1);
    assert_eq!(
        site.get(&status).await,
        json!({"state":"done","pending":{}})
    );
    let after = site.manifest().await;
    let entries = after["data"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let photo = entries.iter().find(|p| p["id"] == untouched["id"]).unwrap();
    assert_eq!(photo["thumbnailUrl"], untouched["thumbnailUrl"]);
    assert_eq!(photo["tags"], json!([]));
}

#[tokio::test]
async fn embedded_motion_photo_and_conflicting_movie() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let movie = b"\x00\x00\x00\x20ftypisom\x00\x00\x02\x00isomiso2avc1mp41";
    let bytes = image_bytes(site.root.path(), false);
    let file = site.root.path().join("sample.jpg");
    assert!(
        Command::new(exiftool())
            .args([
                "-overwrite_original",
                "-XMP-GCamera:MicroVideo=1",
                "-XMP-GCamera:MicroVideoVersion=1",
                "-XMP-GCamera:MicroVideoPresentationTimestampUs=1234"
            ])
            .arg(format!("-XMP-GCamera:MicroVideoOffset={}", movie.len()))
            .arg(&file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut embedded = fs::read(&file).unwrap();
    let offset = embedded.len();
    embedded.extend_from_slice(movie);
    let upload = site.upload("", &[("motion.jpg", &embedded)], 202).await;
    site.task(upload, true).await;
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    assert_eq!(
        p["video"],
        json!({"type":"motion-photo","offset":offset,"size":movie.len(),"presentationTimestamp":1234})
    );
    let (_, range) = site
        .request(
            "GET",
            p["originalUrl"].as_str().unwrap(),
            &[("range", &format!("bytes={offset}-"))],
            vec![],
            206,
        )
        .await;
    assert_eq!(range, movie);
    let dir = site.root.path().join("photos");
    let conflict = site
        .upload("", &[("both.jpg", &embedded), ("both.mp4", movie)], 202)
        .await;
    let error = site.task(conflict, false).await;
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("video_conflict")
    );
    assert_eq!(error["kind"], "process");
    assert_eq!(fs::read(dir.join("both.jpg")).unwrap(), embedded);
    assert_eq!(fs::read(dir.join("both.mp4")).unwrap(), movie);
    fs::write(dir.join("live.mp4"), b"do not replace").unwrap();
    let upload = site
        .upload("", &[("live.jpg", &bytes), ("live.mp4", movie)], 202)
        .await;
    site.task(upload, false).await;
    assert!(!dir.join("live.jpg").exists());
    assert_eq!(fs::read(dir.join("live.mp4")).unwrap(), b"do not replace");
}

#[cfg(unix)]
#[tokio::test]
async fn rechecks_local_prefix_when_the_directory_changes() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    site.data(
        "PUT",
        "/api/admin/storage",
        json!({"driver":"local","prefix":"nested/year"}),
        204,
    )
    .await;
    let bytes = image_bytes(site.root.path(), false);
    let request = site.upload("", &[("pic.jpg", &bytes)], 202).await;
    site.task(request, true).await;
    assert_eq!(site.sync().await["total"], 0);
    let manifest = site.manifest().await;
    let path = site.root.path().join("photos/nested");
    let moved = site.root.path().join("moved");
    fs::rename(&path, &moved).unwrap();
    let missing_mount = site.data("POST", "/api/admin/sync", Value::Null, 200).await;
    site.task(missing_mount, false).await;
    assert_eq!(site.manifest().await, manifest);

    std::os::unix::fs::symlink(&moved, &path).unwrap();
    site.request(
        "GET",
        manifest["data"][0]["originalUrl"].as_str().unwrap(),
        &[],
        vec![],
        404,
    )
    .await;
    let error = site.upload("", &[("copy.jpg", &bytes)], 502).await;
    assert_eq!(error["error"], "bad_path");
    site.request(
        "GET",
        manifest["data"][0]["thumbnailUrl"].as_str().unwrap(),
        &[],
        vec![],
        404,
    )
    .await;
    assert!(!moved.join("year/copy.jpg").exists());
    let sync = site.data("POST", "/api/admin/sync", Value::Null, 200).await;
    site.task(sync, false).await;
    assert_eq!(site.get("/api/admin/summary").await["missing"], 0);
}

#[tokio::test]
async fn recognizes_extended_webp_and_rejects_misnamed_images() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let root = site.root.path();
    let jpg = image_bytes(root, false);
    let out = root.join("photo.webp");
    fs::write(&out, include_bytes!("fixtures/stripes.webp")).unwrap();
    assert!(
        Command::new(exiftool())
            .args(["-overwrite_original", "-Make=Kura"])
            .arg(&out)
            .output()
            .unwrap()
            .status
            .success()
    );
    let webp = fs::read(out).unwrap();
    assert_eq!(&webp[12..16], b"VP8X");
    let upload = site
        .upload(
            "",
            &[
                ("photo.webp", &webp),
                ("mismatch.png", &jpg),
                ("mismatch.avif", include_bytes!("fixtures/ten-bit.heic")),
                ("mismatch.heic", include_bytes!("fixtures/rotated.avif")),
            ],
            202,
        )
        .await;
    let result = site.task(upload, false).await;
    assert_eq!(result["failed"], 3);
    let manifest = site.manifest().await;
    assert_eq!(manifest["data"].as_array().unwrap().len(), 1);
    assert_eq!(manifest["data"][0]["format"], "WEBP");
    assert_eq!(manifest["data"][0]["exif"]["Make"], "Kura");
    assert_eq!(result["kind"], "process");
    assert_eq!(fs::read(root.join("photos/mismatch.png")).unwrap(), jpg);
}

#[tokio::test]
async fn publishes_all_afilmory_image_formats_and_gif() {
    use image::{DynamicImage, Frame, ImageFormat, RgbaImage, codecs::gif::GifEncoder};
    use std::io::Cursor;

    let mut site = Site::new().await;
    site.sign_in(true).await;
    // The fixtures share the same red/blue stripes (first frame for animations).
    // rotated.avif turns them clockwise in the container, putting red on top.
    let stripes = DynamicImage::ImageRgb8(image::RgbImage::from_fn(128, 80, |x, _| {
        image::Rgb(if x < 64 { [255, 0, 0] } else { [0, 0, 255] })
    }));
    let encode = |format| {
        let mut buf = Cursor::new(Vec::new());
        stripes.write_to(&mut buf, format).unwrap();
        buf.into_inner()
    };
    let jpg = encode(ImageFormat::Jpeg);
    let bmp = encode(ImageFormat::Bmp);
    let mut gif = Vec::new();
    GifEncoder::new(&mut gif)
        .encode_frames([
            Frame::new(stripes.to_rgba8()),
            Frame::new(RgbaImage::from_pixel(
                128,
                80,
                image::Rgba([0, 255, 0, 255]),
            )),
        ])
        .unwrap();
    let heic = include_bytes!("fixtures/ten-bit.heic");
    let heif = include_bytes!("fixtures/twelve-bit.heic");
    let avif = include_bytes!("fixtures/rotated.avif");
    let deep_avif = include_bytes!("fixtures/twelve-bit.avif");
    let cases: &[(&str, &[u8], &str)] = &[
        ("photo.JPG", &jpg, "image/jpeg"),
        (
            "photo.jpeg",
            include_bytes!("fixtures/arithmetic.jpeg"),
            "image/jpeg",
        ),
        (
            "photo.png",
            include_bytes!("fixtures/stripes.png"),
            "image/png",
        ),
        (
            "photo.webp",
            include_bytes!("fixtures/animated.webp"),
            "image/webp",
        ),
        ("rotated.avif", avif, "image/avif"),
        ("deep.avif", deep_avif, "image/avif"),
        (
            "sequence.avif",
            include_bytes!("fixtures/sequence.avif"),
            "image/avif",
        ),
        ("photo.bmp", &bmp, "image/bmp"),
        (
            "photo.tiff",
            include_bytes!("fixtures/palette.tiff"),
            "image/tiff",
        ),
        (
            "photo.tif",
            include_bytes!("fixtures/stripes.tif"),
            "image/tiff",
        ),
        ("photo.heic", heic, "image/heic"),
        ("photo.heif", heif, "image/heif"),
        ("photo.HIF", heic, "image/heif"),
        ("photo.gif", &gif, "image/gif"),
    ];
    let files: Vec<_> = cases
        .iter()
        .map(|&(name, bytes, _)| (name, bytes))
        .collect();
    let upload = site.upload("", &files, 202).await;
    site.task(upload, true).await;
    let manifest = site.manifest().await;
    let photos = manifest["data"].as_array().unwrap();
    assert_eq!(photos.len(), cases.len());
    for &(name, bytes, mime) in cases {
        let p = photos.iter().find(|p| p["s3Key"] == name).unwrap();
        let rotated = name == "rotated.avif";
        let (w, h) = if rotated { (80, 128) } else { (128, 80) };
        assert_eq!(p["width"], w, "{name}");
        assert_eq!(p["height"], h, "{name}");
        let (headers, original) = site
            .request("GET", p["originalUrl"].as_str().unwrap(), &[], vec![], 200)
            .await;
        assert_eq!(headers[header::CONTENT_TYPE], mime, "{name}");
        assert_eq!(original, bytes, "{name}");
        let (headers, thumbnail) = site
            .request("GET", p["thumbnailUrl"].as_str().unwrap(), &[], vec![], 200)
            .await;
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        let thumb = image::load_from_memory_with_format(&thumbnail, ImageFormat::Jpeg)
            .unwrap()
            .into_rgb8();
        assert_eq!(thumb.dimensions(), (w, h), "{name}");
        assert!(thumb.get_pixel(w / 4, h / 4)[0] > 220, "{name}");
        assert!(thumb.get_pixel(3 * w / 4, 3 * h / 4)[2] > 220, "{name}");
    }
}
