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
fn original_key(id: &str, ext: &str) -> String {
    format!("originals/{}/{id}.{ext}", &id[..2])
}

fn derivative_key(dir: &str, rev: &str) -> String {
    format!("{dir}/{}/{rev}.jpg", &rev[..2])
}

fn shard_file_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .map(|shard| fs::read_dir(shard.unwrap().path()).unwrap().count())
        .sum()
}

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

    async fn upload(&self, files: &[(&str, &[u8])], expected: u16) -> Value {
        self.upload_tags(&["Color"], files, expected).await
    }

    async fn upload_tags(&self, tags: &[&str], files: &[(&str, &[u8])], expected: u16) -> Value {
        self.submit(tags, files, None, expected).await
    }

    async fn slot(&self, batch: &str, index: usize, files: &[(&str, &[u8])]) -> Value {
        let source = self.get("/api/admin/settings").await["sourceId"].clone();
        let slot = json!({"id":batch,"index":index,"source":source});
        self.submit(&["Color"], files, Some(slot), 202).await
    }

    async fn wait_for_batch(&self, batch: &str, success: bool) -> Value {
        let status = format!("{STUDIO}uploads/{batch}");
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let state = self.get(&status).await;
                if state["state"] == "done" || state["state"] == "failed" {
                    assert_eq!(
                        state["state"],
                        if success { "done" } else { "failed" },
                        "{state}"
                    );
                    return state;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Batch did not finish")
    }

    async fn submit(
        &self,
        tags: &[&str],
        files: &[(&str, &[u8])],
        batch: Option<Value>,
        expected: u16,
    ) -> Value {
        let mut body = format!(
            "--test\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\n{}\r\n",
            json!(tags)
        )
        .into_bytes();
        if let Some(batch) = batch {
            body.extend_from_slice(
                format!(
                    "--test\r\nContent-Disposition: form-data; name=\"batch\"\r\n\r\n{batch}\r\n"
                )
                .as_bytes(),
            );
        }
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
                assert!(
                    children > 0 || job["duplicates"] == job["total"],
                    "Missing processing job"
                );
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

    async fn rebuild(&self) -> Value {
        let task = self
            .data(
                "POST",
                "/api/admin/photos/batch",
                json!({"action":"rebuild","ids":[]}),
                200,
            )
            .await;
        self.task(task, true).await
    }

    async fn job_path(&self, job: &Value, idx: usize, ext: &str) -> PathBuf {
        let id = job["id"].as_str().unwrap();
        let files = self.get(&format!("{STUDIO}jobs/{id}/files")).await;
        let photo = files[idx]["photoId"].as_str().unwrap();
        self.root
            .path()
            .join("photos")
            .join(original_key(photo, ext))
    }

    async fn assert_media_keys(&self, id: &str, image_ext: &str, video: Option<(&str, &[u8])>) {
        use sha2::{Digest, Sha256};
        let db = kura::config::database(&self.root.path().join("data"))
            .await
            .unwrap();
        let (key, companion, digest): (String, Option<String>, String) =
            sqlx::query_as("SELECT key,video,video_checksum FROM photos WHERE id=?")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(key, original_key(id, image_ext));
        assert_eq!(companion, video.map(|(ext, _)| original_key(id, ext)));
        assert_eq!(
            digest,
            video
                .map(|(_, bytes)| hex::encode(Sha256::digest(bytes)))
                .unwrap_or_default()
        );
        db.close().await;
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
    let job = site.upload(&[("bay.jpg", &bytes)], 202).await;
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
    site.upload(&[("../photos/sample.jpg", &bytes)], 400).await;
    site.upload(&[("movie.mov", &bytes)], 400).await;
    let created = site.upload(&[("spring.jpg", &bytes)], 202).await;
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
    assert_eq!(p["tags"], json!(["Light", "Color"]));
    assert_eq!(p["s3Key"], format!("{id}.jpg"));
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
            .join("photos")
            .join(derivative_key(dir, rev))
    };
    let original_thumb = derivative("thumbnails", thumb);
    let original_card = derivative("previews", thumb);
    assert!(original_thumb.is_file() && original_card.is_file());
    for path in ["data/cache", "photos/.kura", "photos/.kura-tmp"] {
        assert!(!site.root.path().join(path).exists());
    }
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
            .join("photos")
            .join(original_key(id, "jpg"))
            .exists()
    );
    assert!(site.manifest().await["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn pagination_batch_edits_and_snapshot_reload_agree() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), true);
    let job = site.upload(&[("seed.jpg", &bytes)], 202).await;
    site.task(job, true).await;

    // Fill more than one SQL batch without decoding hundreds of identical
    // images. The dates and insertion times intentionally tie.
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    sqlx::query(
        "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<130)
         INSERT INTO photos(id,source,key,original_name,stamp,revision,item,created_at,views)
         SELECT printf('%032x',n),source,printf('image-%03d.jpg',n),printf('image-%03d.jpg',n),stamp,printf('%032x',n),
            json_set(item,'$.id',printf('%032x',n),'$.s3Key',printf('image-%03d.jpg',n),
                     '$.digest',printf('%064x',n)),
            created_at,n FROM photos CROSS JOIN seq WHERE original_name='seed.jpg'",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO photo_tags(photo_id,tag_id) SELECT p.id,t.id FROM photos p JOIN tags t ON t.source=p.source AND t.name='Light' WHERE p.original_name!='seed.jpg'").execute(&db).await.unwrap();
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
    let created = site.upload(&[("park.jpg", &bytes)], 202).await;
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
async fn rebuild_uses_only_registered_files_and_scopes_content_to_storage() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let photos = site.root.path().join("photos");
    let path = photos.join("年/旅行");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("view.jpg"), &bytes).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&photos, path.join("loop")).unwrap();
    site.request("POST", "/api/admin/sync", &[], vec![], 404)
        .await;
    let settings = site.get("/api/admin/settings").await;
    assert!(settings["site"].get("scanMinutes").is_none());
    assert!(settings.get("localRoot").is_none());
    assert_eq!(site.rebuild().await["total"], 0);
    site.task(
        site.upload(&[("2025-10-03_view.jpg", &bytes)], 202).await,
        true,
    )
    .await;
    let manifest = site.manifest().await;
    let original_item = &manifest["data"][0];
    assert_eq!(original_item["dateTaken"], "2025-10-03T00:00:00Z");
    let id = original_item["id"].as_str().unwrap();
    let original = photos.join(original_key(id, "jpg"));
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{id}"),
        json!({"title":"Manual title","tags":["Edited"],"description":"Notes"}),
        204,
    )
    .await;
    fs::remove_file(&original).unwrap();
    site.task(site.batch("rebuild", id).await, false).await;
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
    assert_eq!(site.manifest().await["data"], json!([]));
    fs::write(&original, &bytes).unwrap();
    assert_eq!(site.rebuild().await["total"], 1);
    let p = &site.manifest().await["data"][0];
    assert_eq!(p["id"], id);
    assert_eq!(p["title"], "Manual title");
    assert_eq!(p["tags"], json!(["Edited"]));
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
    assert_eq!(site.get("/api/admin/tags").await, json!([]));
    site.task(site.upload(&[("same.jpg", &bytes)], 202).await, true)
        .await;
    assert_ne!(site.manifest().await["data"][0]["id"], id);
    site.data("PUT", "/api/admin/storage", json!({"driver":"local"}), 204)
        .await;
    assert_eq!(site.manifest().await["data"][0]["id"], id);
    assert_eq!(site.get("/api/admin/summary").await["visible"], 1);
    let invalid = site.upload(&[("invalid.jpg", b"not a jpeg")], 202).await;
    let failure = site.task(invalid, false).await;
    assert_eq!(failure["kind"], "process");
    assert_eq!(
        fs::read(site.job_path(&failure, 0, "jpg").await).unwrap(),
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
async fn upload_accepts_one_photo_and_pins_each_position_to_its_content_and_source() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let batch = uuid::Uuid::new_v4().simple().to_string();
    let source = site.get("/api/admin/settings").await["sourceId"].clone();
    let slot = |index| json!({"id":batch,"source":source,"index":index});
    let image = LIVE_PAIR[0].1;
    for files in [
        &[("a.png", image), ("b.png", image)][..],
        &[("a.png", image), ("b.mov", QUICKTIME_HEADER)],
        &[("a.mov", QUICKTIME_HEADER), ("a.mp4", QUICKTIME_HEADER)],
        &[("a.mov", QUICKTIME_HEADER)],
    ] {
        site.upload(files, 400).await;
    }
    site.submit(&[], LIVE_PAIR, Some(slot(200)), 400).await;
    assert_eq!(site.get("/api/admin/jobs").await, json!([]));

    // Two submissions, one receipt. Also exercise a gap left by a cancellation.
    let (first, repeated) = tokio::join!(
        site.slot(&batch, 199, LIVE_PAIR),
        site.slot(&batch, 199, LIVE_PAIR),
    );
    assert_eq!(first["id"], repeated["id"]);
    let result = site.wait_for_batch(&batch, true).await;
    assert_eq!(result["total"], 1);
    assert_eq!(result["results"]["199"]["state"], "done");
    assert_eq!(result["duplicates"], 0);
    site.submit(&[], &LIVE_PAIR[..1], Some(slot(199)), 409)
        .await;
    let jobs = site.get("/api/admin/jobs").await;
    assert_eq!(jobs.as_array().unwrap().len(), 2);
    assert_eq!(site.manifest().await["data"].as_array().unwrap().len(), 1);
    site.data(
        "PUT",
        "/api/admin/storage",
        json!({"driver":"local","prefix":"another"}),
        204,
    )
    .await;
    let conflict = site.submit(&[], LIVE_PAIR, Some(slot(0)), 409).await;
    assert_eq!(conflict["error"], "source_changed");
    assert_eq!(site.get("/api/admin/jobs").await, json!([]));
    assert_eq!(site.manifest().await["data"], json!([]));
}

#[tokio::test]
async fn batch_details_include_every_position_past_the_activity_limit() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let batch = uuid::Uuid::new_v4().simple().to_string();
    let source = site.get("/api/admin/settings").await["sourceId"].clone();
    for i in (0..105).rev() {
        site.submit(
            &["Travel"],
            &LIVE_PAIR[..1],
            Some(json!({"id":batch,"index":i,"source":source})),
            202,
        )
        .await;
    }
    let status = site.wait_for_batch(&batch, true).await;
    assert_eq!(status["total"], 105);
    assert_eq!(status["results"].as_object().unwrap().len(), 105);
    assert_eq!(status["duplicates"], 104);
    let jobs = site.get("/api/admin/jobs").await;
    assert_eq!(jobs.as_array().unwrap().len(), 2);
    let upload = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["kind"] == "upload")
        .unwrap();
    assert_eq!(upload["total"], 105);
    assert_eq!(upload["duplicates"], 104);
    let details = site
        .get(&format!(
            "{STUDIO}jobs/{}/files",
            upload["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(details.as_array().unwrap().len(), 105);
    assert_eq!(details[0]["idx"], 0);
    assert_eq!(details[104]["idx"], 104);
    assert_eq!(details[104]["state"], "done");
    assert_eq!(
        shard_file_count(&site.root.path().join("photos/originals")),
        1
    );
}

#[tokio::test]
async fn interrupted_request_releases_both_the_completed_and_partial_parts() {
    use futures_util::{StreamExt, stream};

    let mut site = Site::new().await;
    site.sign_in(true).await;
    let mut first =
        b"--test\r\nContent-Disposition: form-data; name=\"files\"; filename=\"a.mov\"\r\n\r\n"
            .to_vec();
    first.extend_from_slice(QUICKTIME_HEADER);
    first.extend_from_slice(
        b"\r\n--test\r\nContent-Disposition: form-data; name=\"files\"; filename=\"a.png\"\r\n\r\n",
    );
    let stream = stream::iter(std::iter::once(first).chain((0..24).map(|_| vec![42u8; 262144])))
        .then(|part| async move {
            tokio::time::sleep(Duration::from_millis(4)).await;
            Ok::<_, std::io::Error>(part)
        })
        .chain(stream::pending());
    let req = Request::post("/api/admin/uploads")
        .header(header::COOKIE, &site.cookie)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=test")
        .body(Body::from_stream(stream))
        .unwrap();
    let transfer = tokio::spawn(site.router.clone().oneshot(req));
    let path = site.root.path().join("photos/uploads");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let sizes: Vec<_> = fs::read_dir(&path)
                .unwrap()
                .filter_map(|entry| entry.ok()?.metadata().ok().map(|meta| meta.len()))
                .collect();
            if sizes.len() == 2 && sizes.iter().any(|size| *size > 1048576) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Both parts should have started");
    transfer.abort();
    assert!(transfer.await.unwrap_err().is_cancelled());
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM incoming_files")
                .fetch_one(&db)
                .await
                .unwrap();
            if rows == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("The interrupted request should release its staging entries");
    assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    assert_eq!(site.get("/api/admin/jobs").await, json!([]));
}

#[tokio::test]
async fn reupload_repairs_a_failed_processors_missing_companion() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let root = site.root.path().join("photos");
    fs::write(root.join("previews"), b"blocked").unwrap();
    let first = site.task(site.upload(LIVE_PAIR, 202).await, false).await;
    let image = site.job_path(&first, 0, "png").await;
    let movie = site.job_path(&first, 0, "mov").await;
    let original_time = fs::metadata(&image).unwrap().modified().unwrap();
    fs::remove_file(root.join("previews")).unwrap();
    fs::remove_file(&movie).unwrap();
    let again = site.upload_tags(&["Blue"], LIVE_PAIR, 202).await;
    let final_state = site
        .wait_for_batch(again["id"].as_str().unwrap(), true)
        .await;
    assert_eq!(final_state["duplicates"], 1);
    assert_eq!(fs::read(movie).unwrap(), QUICKTIME_HEADER);
    assert_eq!(
        fs::metadata(image).unwrap().modified().unwrap(),
        original_time
    );
    assert_eq!(shard_file_count(&root.join("originals")), 2);
    let manifest = site.manifest().await;
    assert_eq!(manifest["data"].as_array().unwrap().len(), 1);
    assert_eq!(manifest["data"][0]["tags"], json!(["Color", "Blue"]));
    assert_eq!(
        site.wait_for_job(first["id"].as_str().unwrap()).await["state"],
        "done"
    );
}

#[tokio::test]
async fn processing_preserves_order_and_skips_failed_preparations() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let other = [bytes.as_slice(), b"tail"].concat();
    let batch = uuid::Uuid::new_v4().simple().to_string();
    site.slot(&batch, 0, &[("2025-04-01_a.jpg", &bytes)]).await;
    site.slot(&batch, 1, &[("2025-04-01_b.jpg", b"not a jpeg")])
        .await;
    site.slot(&batch, 2, &[("2025-04-01_c.jpg", &other)]).await;
    let failure = site.wait_for_batch(&batch, false).await;
    assert_eq!(failure["total"], 3);
    assert_eq!(failure["pending"]["1"]["error"], "bad_image");
    let jobs = site.get("/api/admin/jobs").await;
    assert_eq!(jobs.as_array().unwrap().len(), 2);
    let process = &jobs[0];
    assert_eq!(process["kind"], "process");
    assert_eq!(process["done"], 3);
    assert_eq!(process["failed"], 1);
    let files = site
        .get(&format!(
            "{STUDIO}jobs/{}/files",
            process["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(files[1]["name"], "2025-04-01_b.jpg");
    assert_eq!(files[1]["jobId"], failure["pending"]["1"]["jobId"]);
    let before = site.manifest().await;
    assert_eq!(before["data"].as_array().unwrap().len(), 2);
    assert_eq!(before["data"][0]["title"], "c");
    assert_eq!(before["data"][1]["title"], "a");
    let new = [bytes.as_slice(), b"replaced"].concat();
    site.task(site.upload(&[("2025-04-01_b.jpg", &new)], 202).await, true)
        .await;
    let after = site.manifest().await;
    assert_eq!(after["data"][0]["title"], "b");
    assert_eq!(after["data"][1], before["data"][0]);
    assert_eq!(after["data"][2], before["data"][1]);
}

#[tokio::test]
async fn interrupted_job_survives_restart() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    let source = site.upload(&[("first.jpg", &bytes)], 202).await;
    site.task(source, true).await;
    let before = site.manifest().await;
    // Recreate the durable state left by a process exit between claim and publication.
    sqlx::query("INSERT INTO jobs(id,source,kind,state,payload) SELECT 'testjob',source,'rebuild','running','{\"kind\":\"rebuild\",\"ids\":[]}' FROM photos LIMIT 1")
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
    assert_eq!(reopened.get("/api/admin/summary").await["visible"], 1);
    assert_ne!(
        reopened.manifest().await["data"][0]["thumbnailUrl"],
        before["data"][0]["thumbnailUrl"]
    );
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
    let tags = "/api/admin/tags";
    for name in ["Color", "Erase", "Later", "Merged"] {
        site.data("POST", tags, json!({"name":name}), 204).await;
    }
    let a = site
        .upload_tags(&["Color", "Erase", "Merged"], &[("first.png", image)], 202)
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !site.root.path().join("started").exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let repeated = site
        .upload_tags(&["Later"], &[("copy.png", image)], 202)
        .await;
    let duplicate = site.wait_for_job(repeated["id"].as_str().unwrap()).await;
    assert_eq!(duplicate["duplicates"], 1);
    assert_eq!(
        duplicate["addedTags"], 0,
        "The shared processor has not published the tags yet"
    );
    let other = image_bytes(site.root.path(), false);
    let b = site.upload(&[("second.jpg", &other)], 202).await;
    let second = tokio::time::timeout(
        Duration::from_secs(4),
        site.wait_for_job(b["id"].as_str().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(second["state"], "done");
    assert_eq!(fs::read(site.job_path(&b, 0, "jpg").await).unwrap(), other);
    assert!(site.manifest().await["data"].as_array().unwrap().is_empty());
    let state = site
        .get(&format!(
            "{STUDIO}uploads/{}",
            repeated["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(state["pending"]["0"]["phase"], "process");
    assert_eq!(state["pending"]["0"]["state"], "processing");
    let rows = site.get(tags).await;
    // A repeated rename must leave the queued tag selection intact.
    for _ in 0..2 {
        site.data(
            "PATCH",
            &format!("{tags}/{}", rows[0]["id"]),
            json!({"name":"Tint, shade，色彩"}),
            204,
        )
        .await;
    }
    site.request(
        "DELETE",
        &format!("{tags}/{}", rows[1]["id"]),
        &[],
        vec![],
        204,
    )
    .await;
    site.data(
        "POST",
        &format!("{tags}/{}/merge", rows[2]["id"]),
        json!({"targetId":rows[3]["id"]}),
        204,
    )
    .await;
    fs::write(site.root.path().join("resume"), "").unwrap();
    site.task(a, true).await;
    site.task(b, true).await;
    let first = site.get("/api/admin/photos?tag=Merged").await;
    assert_eq!(first["items"][0]["originalName"], "first.png");
    assert_eq!(
        first["items"][0]["tags"],
        json!(["Tint, shade，色彩", "Merged"])
    );
    assert_eq!(site.get(tags).await.as_array().unwrap().len(), 2);
    let state = site
        .get(&format!(
            "{STUDIO}uploads/{}",
            repeated["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(state["state"], "done");
    assert_eq!(state["pending"], json!({}));
    assert_eq!(state["results"]["0"]["state"], "duplicate");
    assert_eq!(site.manifest().await["data"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn repeated_file_waits_for_the_first_files_publication() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let batch = uuid::Uuid::new_v4().simple().to_string();
    let job = site.slot(&batch, 0, &[("first.png", image)]).await;
    site.slot(&batch, 1, &[("copy.png", image)]).await;
    site.wait_for_batch(&batch, true).await;
    let url = format!("{STUDIO}uploads/{batch}");
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    // Recreate a shared processor in the interval between indexing and the
    // public snapshot swap, even when the first job normally finishes faster.
    let process: String =
        sqlx::query_scalar("UPDATE jobs SET state='running' WHERE upload_id=? RETURNING id")
            .bind(job["id"].as_str().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    sqlx::query("UPDATE job_files SET processor_id=? WHERE duplicate=1")
        .bind(process)
        .execute(&db)
        .await
        .unwrap();
    let published = site.get(&url).await;
    assert_eq!(published["duplicates"], 1);
    assert_eq!(published["results"]["1"]["state"], "duplicate");
    sqlx::query("UPDATE job_files SET photo_id='awaiting-snapshot'")
        .execute(&db)
        .await
        .unwrap();
    let state = site.get(&url).await;
    assert_eq!(state["total"], 2);
    assert_eq!(state["results"], json!({}));
    assert_eq!(state["pending"]["0"]["state"], "publishing");
    assert_eq!(state["pending"]["1"]["state"], "publishing");
}

#[tokio::test]
async fn derivative_failure_keeps_the_original_and_retries_after_restart() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let root = site.root.path();
    let image = include_bytes!("fixtures/stripes.png");
    let photos = root.join("photos");
    // Block just the sharing card write, after the thumbnail has succeeded.
    let blocked = photos.join("previews");
    fs::write(&blocked, b"not a directory").unwrap();
    let upload = site.upload(&[("photo.png", image)], 202).await;
    let id = upload["id"].as_str().unwrap();
    let job = site.task(upload.clone(), false).await;
    assert_eq!(job["kind"], "process");
    assert_eq!(job["uploadId"], id);
    assert_eq!(site.wait_for_job(id).await["state"], "done");
    assert_eq!(
        fs::read(site.job_path(&job, 0, "png").await).unwrap(),
        image
    );
    assert_eq!(shard_file_count(&photos.join("thumbnails")), 0);
    assert_eq!(fs::read_dir(photos.join("uploads")).unwrap().count(), 0);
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
    let another = site
        .upload_tags(&["Blue"], &[("other.png", image)], 202)
        .await;
    let other_id = another["id"].as_str().unwrap();
    assert_eq!(site.wait_for_job(other_id).await["duplicates"], 1);
    let other_progress = format!("{STUDIO}uploads/{other_id}");
    let pending = site.wait_for_batch(other_id, false).await;
    assert_eq!(pending["state"], "failed");
    assert_eq!(site.wait_for_job(other_id).await["addedTags"], 0);
    assert_eq!(pending["pending"]["0"]["jobId"], processing);
    assert_eq!(pending["results"], json!({}));
    fs::remove_file(blocked).unwrap();
    assert_eq!(
        site.rebuild().await["total"],
        0,
        "A rebuild cannot take over unfinished processing"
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
    assert_eq!(reopened.get(&details).await[0]["name"], "photo.png");
    let retry = reopened
        .data(
            "POST",
            &format!("{STUDIO}jobs/{processing}/retry"),
            Value::Null,
            200,
        )
        .await;
    reopened.task(retry, true).await;
    assert_eq!(reopened.get(&progress).await["state"], "done");
    assert_eq!(reopened.get(&progress).await["pending"], json!({}));
    assert_eq!(reopened.get(&details).await[0]["state"], "done");
    let settled = reopened.get(&other_progress).await;
    assert_eq!(settled["state"], "done");
    assert_eq!(settled["pending"], json!({}));
    assert_eq!(settled["results"]["0"]["state"], "duplicate");
    assert_eq!(settled["addedTags"], 1);
    assert_eq!(reopened.wait_for_job(other_id).await["addedTags"], 1);
    assert_eq!(
        reopened.manifest().await["data"][0]["tags"],
        json!(["Color", "Blue"])
    );
    assert!(photos.join("previews").is_dir());
}

#[tokio::test]
async fn dismissed_and_missing_live_photos_reuse_their_originals_safely() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let files: &[(&str, &[u8])] = &[("first.png", image), ("first.MOV", QUICKTIME_HEADER)];
    let photos = site.root.path().join("photos");
    let previews = photos.join("previews");
    fs::write(&previews, b"blocked").unwrap();
    let first = site.upload(files, 202).await;
    let failed = site.task(first.clone(), false).await;
    let original = site.job_path(&failed, 0, "png").await;
    let movie = site.job_path(&failed, 0, "mov").await;
    let modified = fs::metadata(&original).unwrap().modified().unwrap();
    let process = failed["id"].as_str().unwrap();
    let repeated = site.upload_tags(&["Dismissed"], files, 202).await;
    let repeated = repeated["id"].as_str().unwrap();
    assert_eq!(site.wait_for_job(repeated).await["duplicates"], 1);
    let shared = format!("{STUDIO}uploads/{repeated}");
    site.wait_for_batch(repeated, false).await;
    site.request(
        "DELETE",
        &format!("{STUDIO}jobs/{process}"),
        &[],
        vec![],
        204,
    )
    .await;
    assert_eq!(
        site.get(&format!(
            "{STUDIO}uploads/{}",
            first["id"].as_str().unwrap()
        ))
        .await["discarded"],
        json!([0])
    );
    assert_eq!(site.get(&shared).await["discarded"], json!([0]));
    assert!(movie.exists() && original.exists());
    fs::remove_file(previews).unwrap();
    site.task(site.upload(files, 202).await, true).await;
    // Publishing the same content later must not resurrect dismissed jobs.
    assert_eq!(site.get(&shared).await["discarded"], json!([0]));
    assert_eq!(site.get(&shared).await["results"], json!({}));
    assert_eq!(site.wait_for_job(repeated).await["addedTags"], 0);
    assert_eq!(
        site.get(&format!("{STUDIO}jobs/{repeated}/files")).await[0]["addedTags"],
        0
    );
    let photo = &site.manifest().await["data"][0];
    assert_eq!(photo["tags"], json!(["Color"]));
    let id = photo["id"].as_str().unwrap();
    assert_eq!(original, photos.join(original_key(id, "png")));
    assert_eq!(
        fs::metadata(&original).unwrap().modified().unwrap(),
        modified
    );
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{id}"),
        json!({"title":"Manual","description":"Saved","tags":["Sea"]}),
        204,
    )
    .await;
    fs::remove_file(&movie).unwrap();
    site.task(site.batch("rebuild", id).await, false).await;
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
    fs::write(&movie, b"unrelated").unwrap();
    let conflict = site.task(site.upload(files, 202).await, false).await;
    assert_eq!(conflict["kind"], "upload");
    assert_eq!(fs::read(&movie).unwrap(), b"unrelated");
    fs::remove_file(&movie).unwrap();
    let renamed: &[(&str, &[u8])] = &[("new.png", image), ("new.mov", QUICKTIME_HEADER)];
    site.task(site.upload_tags(&["Sky"], renamed, 202).await, true)
        .await;
    let item = &site.get("/api/admin/photos").await["items"][0];
    assert_eq!(item["id"], id);
    assert_eq!(item["originalName"], "first.png");
    assert_eq!(item["title"], "Manual");
    assert_eq!(item["description"], "Saved");
    assert_eq!(item["tags"], json!(["Sea", "Sky"]));
    assert_eq!(
        fs::metadata(&original).unwrap().modified().unwrap(),
        modified
    );
    assert_eq!(fs::read(&movie).unwrap(), QUICKTIME_HEADER);
    assert_eq!(site.get("/api/admin/summary").await["missing"], 0);
    assert_eq!(
        site.task(site.upload(files, 202).await, true).await["duplicates"],
        1
    );
    site.batch("remove", id).await;
    site.task(site.batch("delete", id).await, true).await;
    assert!(!original.exists() && !movie.exists());
    site.task(site.upload(files, 202).await, true).await;
    assert_ne!(site.manifest().await["data"][0]["id"], id);
}

#[tokio::test]
async fn previews_only_use_the_selected_storage() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = include_bytes!("fixtures/stripes.png");
    site.task(site.upload(&[("first.png", bytes)], 202).await, true)
        .await;
    let photo = &site.manifest().await["data"][0];
    let id = photo["id"].as_str().unwrap();
    let rev = photo["thumbnailUrl"]
        .as_str()
        .unwrap()
        .split_once("?v=")
        .unwrap()
        .1;
    let root = site.root.path();
    let cache = root.join("data/cache").join(rev);
    fs::create_dir_all(&cache).unwrap();
    // Neither a stale local cache nor unrelated hidden files may become public.
    for (folder, name, url) in [
        ("thumbnails", "thumb.jpg", "thumbnailUrl"),
        ("previews", "og.jpg", "ogImageUrl"),
    ] {
        let path = root.join("photos").join(derivative_key(folder, rev));
        fs::rename(path, cache.join(name)).unwrap();
        let hidden = root.join("photos/.kura").join(folder);
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join(format!("{rev}.jpg")), b"unrelated").unwrap();
        site.request("GET", photo[url].as_str().unwrap(), &[], vec![], 404)
            .await;
    }
    site.request(
        "GET",
        &format!("{STUDIO}photos/{id}/thumb"),
        &[],
        vec![],
        404,
    )
    .await;
    site.task(site.batch("rebuild", id).await, true).await;
    let rebuilt = &site.manifest().await["data"][0];
    for url in ["thumbnailUrl", "ogImageUrl"] {
        site.request("GET", rebuilt[url].as_str().unwrap(), &[], vec![], 200)
            .await;
    }
    assert!(cache.join("thumb.jpg").is_file() && cache.join("og.jpg").is_file());
    for dir in ["thumbnails", "previews"] {
        assert_eq!(
            fs::read(root.join(format!("photos/.kura/{dir}/{rev}.jpg"))).unwrap(),
            b"unrelated"
        );
    }
}

#[tokio::test]
async fn content_is_unique_per_storage_for_both_inserts_and_updates() {
    use sqlx::Connection;
    let mut db = sqlx::SqliteConnection::connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!().run(&mut db).await.unwrap();
    let insert = "INSERT INTO photos(id,source,key,original_name,revision,stamp,item)
                  VALUES(?1,?2,?1||'.jpg','file.jpg',?1,'stamp',json_object('digest',?3))";
    for (id, source, digest) in [
        ("first", "a", "same"),
        ("second", "a", "other"),
        ("third", "b", "same"),
    ] {
        sqlx::query(insert)
            .bind(id)
            .bind(source)
            .bind(digest)
            .execute(&mut db)
            .await
            .unwrap();
    }
    let error = sqlx::query(insert)
        .bind("fourth")
        .bind("a")
        .bind("same")
        .execute(&mut db)
        .await
        .unwrap_err();
    assert!(error.as_database_error().unwrap().is_unique_violation());
    let error =
        sqlx::query("UPDATE photos SET item=json_set(item,'$.digest','same') WHERE id='second'")
            .execute(&mut db)
            .await
            .unwrap_err();
    assert!(error.as_database_error().unwrap().is_unique_violation());
}

#[tokio::test]
async fn media_uses_stored_keys_and_revision_independently_of_public_names() {
    use sha2::{Digest, Sha256};
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let files: &[(&str, &[u8])] = &[("shore.png", image), ("shore.MOV", QUICKTIME_HEADER)];
    site.task(site.upload(files, 202).await, true).await;
    let photo = &site.manifest().await["data"][0];
    let id = photo["id"].as_str().unwrap();
    let library = site.root.path().join("photos");
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    let revision: String = sqlx::query_scalar("SELECT revision FROM photos WHERE id=?")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    let thumb = library.join(derivative_key("thumbnails", &revision));
    let card = library.join(derivative_key("previews", &revision));
    // Use content hashes as filenames without changing the photo ID or its public URLs.
    let image_key = original_key(&hex::encode(Sha256::digest(image)), "png");
    let video_key = original_key(&hex::encode(Sha256::digest(QUICKTIME_HEADER)), "mov");
    for (ext, key) in [("png", &image_key), ("mov", &video_key)] {
        let dst = library.join(key);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::rename(library.join(original_key(id, ext)), dst).unwrap();
    }
    let url = format!("/media/{id}/thumb.jpg");
    sqlx::query(
        "UPDATE photos SET key=?,video=?,item=json_set(item,'$.thumbnailUrl',?) WHERE id=?",
    )
    .bind(&image_key)
    .bind(&video_key)
    .bind(&url)
    .bind(id)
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
    let mut site = Site::open(root).await;
    site.cookie = cookie;
    let data = site.manifest().await;
    let current = &data["data"][0];
    assert_eq!(current["thumbnailUrl"], url);
    assert!(!data.to_string().contains(&image_key));
    assert!(!data.to_string().contains(&video_key));
    for (url, file) in [
        (url, &thumb),
        (format!("{STUDIO}photos/{id}/thumb"), &thumb),
        (format!("/og/{id}"), &card),
    ] {
        let (_, body) = site.request("GET", &url, &[], vec![], 200).await;
        assert_eq!(body, fs::read(file).unwrap());
    }
    for (url, bytes) in [
        (&current["originalUrl"], image.as_slice()),
        (&current["video"]["videoUrl"], QUICKTIME_HEADER),
    ] {
        assert_eq!(
            site.request("GET", url.as_str().unwrap(), &[], vec![], 200)
                .await
                .1,
            bytes
        );
    }
    assert_eq!(site.rebuild().await["done"], 1);
    assert_eq!(site.manifest().await["data"][0]["id"], id);
    assert!(!thumb.exists() && !card.exists());
    assert_eq!(
        site.task(site.upload(files, 202).await, true).await["duplicates"],
        1
    );
    site.batch("remove", id).await;
    site.task(site.batch("delete", id).await, true).await;
    assert!(!library.join(image_key).exists() && !library.join(video_key).exists());
}

#[tokio::test]
async fn recovers_stored_batch_and_cleans_only_owned_abandoned_objects() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let photo = include_bytes!("fixtures/stripes.png");
    let library = site.root.path().join("photos");
    let incoming = library.join("uploads");
    let thumb = |rev: &str| library.join(derivative_key("thumbnails", rev));
    // This unfinished transfer and its incoming object must survive recovery.
    fs::write(library.join("conflict.png"), b"different").unwrap();
    fs::write(library.join("originals"), b"block storage").unwrap();
    let failed = site.upload(&[("conflict.png", photo)], 202).await;
    site.task(failed.clone(), false).await;
    fs::remove_file(library.join("originals")).unwrap();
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
    use sha2::{Digest, Sha256};
    let photo_id = uuid::Uuid::new_v4().simple().to_string();
    let key = original_key(&photo_id, "png");
    fs::create_dir_all(library.join(&key).parent().unwrap()).unwrap();
    fs::write(library.join(&key), photo).unwrap();
    sqlx::query(
        "INSERT INTO jobs(id,source,kind,state,payload,total) VALUES(?,?,'upload','running',?,1)",
    )
    .bind(&batch)
    .bind(&source)
    .bind(json!({"kind":"upload","tags":["Recovered"]}).to_string())
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO job_files(job_id,idx,key,state,original_name,tags,photo_id,checksum)
                 VALUES(?,0,?,'stored','stored.png',json_array('Recovered'),?,?)",
    )
    .bind(&batch)
    .bind(&key)
    .bind(&photo_id)
    .bind(hex::encode(Sha256::digest(photo)))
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
    for rev in [&abandoned, &unknown] {
        fs::create_dir_all(thumb(rev).parent().unwrap()).unwrap();
    }
    fs::write(thumb(&abandoned), b"orphan").unwrap();
    fs::write(thumb(&unknown), b"unrelated").unwrap();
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
    assert!(!thumb(&abandoned).exists());
    assert!(thumb(&unknown).exists());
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

const LIVE_PAIR: &[(&str, &[u8])] = &[
    ("live.png", include_bytes!("fixtures/stripes.png")),
    ("live.mov", QUICKTIME_HEADER),
];

#[tokio::test]
async fn original_video_is_checked_before_retrying_publication() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let movie = [QUICKTIME_HEADER, b"one"].concat();
    let replaced = [QUICKTIME_HEADER, b"two"].concat();
    let pair: &[(&str, &[u8])] = &[("live.png", image), ("live.mov", &movie)];
    let photos = site.root.path().join("photos");
    let previews = photos.join("previews");
    fs::write(&previews, b"blocked").unwrap();
    let failed = site.task(site.upload(pair, 202).await, false).await;
    assert_eq!(failed["kind"], "process");
    let path = site.job_path(&failed, 0, "mov").await;
    fs::remove_file(previews).unwrap();
    let retry = format!("{STUDIO}jobs/{}/retry", failed["id"].as_str().unwrap());

    // The replacement is a valid movie with the same length as the original.
    fs::write(&path, &replaced).unwrap();
    let changed = site
        .task(site.data("POST", &retry, Value::Null, 200).await, false)
        .await;
    assert!(changed["message"].as_str().unwrap().starts_with("changed"));
    assert_eq!(site.manifest().await["data"], json!([]));
    assert_eq!(shard_file_count(&photos.join("thumbnails")), 0);
    assert_eq!(fs::read(&path).unwrap(), replaced);

    fs::write(&path, &movie).unwrap();
    site.task(site.data("POST", &retry, Value::Null, 200).await, true)
        .await;
    let manifest = site.manifest().await;
    let id = manifest["data"][0]["id"].as_str().unwrap();
    site.assert_media_keys(id, "png", Some(("mov", &movie)))
        .await;
    assert_eq!(
        site.task(site.upload(pair, 202).await, true).await["duplicates"],
        1
    );
    site.task(
        site.upload(&[("new.png", image), ("new.mov", &replaced)], 202)
            .await,
        true,
    )
    .await;
    assert_eq!(site.manifest().await["data"].as_array().unwrap().len(), 2);
}

// Fail after OpenDAL commits the original, before job_files can record success.
async fn interrupt_original_store(site: &Site, files: &[(&str, &[u8])]) -> Value {
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER interrupt_store BEFORE UPDATE OF state ON job_files
         WHEN NEW.state='stored' BEGIN SELECT raise(ABORT,'interrupted store'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let failed = site.task(site.upload(files, 202).await, false).await;
    sqlx::query("DROP TRIGGER interrupt_store")
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    assert_eq!(failed["kind"], "upload");
    assert_eq!(failed["message"], "database_failed");
    failed
}

#[tokio::test]
async fn original_survives_a_failed_state_update_and_discard_without_duplication() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = &LIVE_PAIR[..1];
    let failed = interrupt_original_store(&site, files).await;
    let original = site.job_path(&failed, 0, "png").await;
    let photos = site.root.path().join("photos");
    assert_eq!(fs::read(&original).unwrap(), files[0].1);
    let url = format!("{STUDIO}jobs/{}", failed["id"].as_str().unwrap());
    site.request("DELETE", &url, &[], vec![], 204).await;
    assert_eq!(fs::read_dir(photos.join("uploads")).unwrap().count(), 0);
    assert_eq!(fs::read(&original).unwrap(), files[0].1);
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
    assert_eq!(reopened.manifest().await["data"], json!([]));
    let published = reopened.task(reopened.upload(files, 202).await, true).await;
    assert_eq!(reopened.job_path(&published, 0, "png").await, original);
    assert_eq!(shard_file_count(&photos.join("originals")), 1);
}

#[tokio::test]
async fn original_pair_is_reused_even_before_discarding_an_interrupted_upload() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files: &[(&str, &[u8])] = &[
        ("live.mov", QUICKTIME_HEADER),
        ("live.png", include_bytes!("fixtures/stripes.png")),
    ];
    let failed = interrupt_original_store(&site, files).await;
    let original = site.job_path(&failed, 0, "png").await;
    let video = site.job_path(&failed, 0, "mov").await;
    let published = site.task(site.upload(files, 202).await, true).await;
    let url = format!("{STUDIO}jobs/{}", failed["id"].as_str().unwrap());
    site.request("DELETE", &url, &[], vec![], 204).await;
    assert_eq!(site.job_path(&published, 0, "png").await, original);
    assert_eq!(fs::read(original).unwrap(), files[1].1);
    assert_eq!(fs::read(video).unwrap(), QUICKTIME_HEADER);
    assert_eq!(
        shard_file_count(&site.root.path().join("photos/originals")),
        2
    );
}

#[tokio::test]
async fn original_pair_is_kept_while_another_upload_can_resume_it() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = LIVE_PAIR;
    let first = interrupt_original_store(&site, files).await;
    let second = interrupt_original_store(&site, files).await;
    let image = site.job_path(&first, 0, "png").await;
    let video = site.job_path(&first, 0, "mov").await;
    assert_eq!(site.job_path(&second, 0, "png").await, image);
    fs::remove_file(&video).unwrap();

    let discard = format!("{STUDIO}jobs/{}", first["id"].as_str().unwrap());
    site.request("DELETE", &discard, &[], vec![], 204).await;
    assert_eq!(fs::read(&image).unwrap(), files[0].1);
    let retry = format!("{STUDIO}jobs/{}/retry", second["id"].as_str().unwrap());
    let published = site
        .task(site.data("POST", &retry, Value::Null, 200).await, true)
        .await;
    assert_eq!(site.job_path(&published, 0, "png").await, image);
    assert_eq!(fs::read(video).unwrap(), QUICKTIME_HEADER);
    assert_eq!(
        shard_file_count(&site.root.path().join("photos/originals")),
        2
    );
}

#[tokio::test]
async fn original_pair_discard_cleans_only_an_owned_incomplete_copy() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = LIVE_PAIR;
    let failed = interrupt_original_store(&site, files).await;
    let image = site.job_path(&failed, 0, "png").await;
    let video = site.job_path(&failed, 0, "mov").await;
    // Recreate the window between committing the still and the companion.
    fs::remove_file(video).unwrap();
    assert_eq!(fs::read(&image).unwrap(), files[0].1);
    let url = format!("{STUDIO}jobs/{}", failed["id"].as_str().unwrap());
    site.request("DELETE", &url, &[], vec![], 204).await;
    assert!(!image.exists());
    site.task(site.upload(files, 202).await, true).await;
    assert_eq!(
        shard_file_count(&site.root.path().join("photos/originals")),
        2
    );
}

#[tokio::test]
async fn original_pair_discard_preserves_an_unrelated_companion() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = LIVE_PAIR;
    let failed = interrupt_original_store(&site, files).await;
    let image = site.job_path(&failed, 0, "png").await;
    let video = site.job_path(&failed, 0, "mov").await;
    // A different writer won the race for the companion's destination.
    fs::remove_file(&video).unwrap();
    fs::write(&video, b"unrelated").unwrap();
    let url = format!("{STUDIO}jobs/{}", failed["id"].as_str().unwrap());
    site.request("DELETE", &url, &[], vec![], 204).await;
    assert_eq!(fs::read(&video).unwrap(), b"unrelated");
    assert!(!image.exists());
    let published = site.task(site.upload(files, 202).await, true).await;
    assert_ne!(site.job_path(&published, 0, "mov").await, video);
    assert_eq!(fs::read(&video).unwrap(), b"unrelated");
}

#[tokio::test]
async fn original_discard_keeps_a_retryable_job_when_storage_is_unavailable() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = &LIVE_PAIR[..1];
    let failed = interrupt_original_store(&site, files).await;
    let original = site.job_path(&failed, 0, "png").await;
    let photos = site.root.path().join("photos");
    let originals = photos.join("originals");
    let offline = photos.join("offline");
    fs::rename(&originals, &offline).unwrap();
    fs::write(&originals, b"unavailable").unwrap();
    let id = failed["id"].as_str().unwrap();
    let url = format!("{STUDIO}jobs/{id}");
    site.request("DELETE", &url, &[], vec![], 502).await;
    assert_eq!(site.wait_for_job(id).await["state"], "failed");
    assert!(photos.join(format!("uploads/{id}-0")).is_file());
    fs::remove_file(&originals).unwrap();
    fs::rename(offline, &originals).unwrap();
    let retry = site
        .data("POST", &format!("{url}/retry"), Value::Null, 200)
        .await;
    let published = site.task(retry, true).await;
    assert_eq!(site.job_path(&published, 0, "png").await, original);
    assert_eq!(shard_file_count(&originals), 1);
    assert_eq!(fs::read_dir(photos.join("uploads")).unwrap().count(), 0);
}

#[tokio::test]
async fn original_repair_keeps_its_database_owner_during_storage() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let files = &LIVE_PAIR[..1];
    let uploaded = site.task(site.upload(files, 202).await, true).await;
    let image = site.job_path(&uploaded, 0, "png").await;
    let manifest = site.manifest().await;
    let photo = manifest["data"][0]["id"].as_str().unwrap();
    fs::remove_file(&image).unwrap();
    site.task(site.batch("rebuild", photo).await, false).await;

    // Recreate the interval after a repair selects the missing photo's key
    // but before the upload worker commits the new object.
    let repair = interrupt_original_store(&site, files).await;
    assert_eq!(site.job_path(&repair, 0, "png").await, image);
    fs::remove_file(&image).unwrap();
    let job = repair["id"].as_str().unwrap();
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET state='running' WHERE id=?")
        .bind(job)
        .execute(&db)
        .await
        .unwrap();
    let deletion = site.task(site.batch("delete", photo).await, false).await;
    assert!(
        deletion["message"]
            .as_str()
            .unwrap()
            .starts_with("upload_pending")
    );
    sqlx::query("UPDATE jobs SET state='failed' WHERE id=?")
        .bind(job)
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    let retry = format!("{STUDIO}jobs/{job}/retry");
    site.task(site.data("POST", &retry, Value::Null, 200).await, true)
        .await;
    assert_eq!(site.manifest().await["data"][0]["id"], photo);
    assert_eq!(fs::read(image).unwrap(), files[0].1);
}

#[tokio::test]
async fn retry_checks_both_members_of_an_interrupted_live_photo() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let movie = QUICKTIME_HEADER;
    let photos = site.root.path().join("photos");
    fs::write(photos.join("originals"), b"blocked").unwrap();
    let request = site
        .upload(&[("pair.jpg", &bytes), ("pair.mov", movie)], 202)
        .await;
    let job = site.task(request, false).await;
    assert_eq!(job["kind"], "upload");
    fs::remove_file(photos.join("originals")).unwrap();
    // Simulate a retry after the image was committed, with the video path
    // occupied by a different object. Neither file may be overwritten.
    let image_path = site.job_path(&job, 0, "jpg").await;
    let movie_path = site.job_path(&job, 0, "mov").await;
    fs::create_dir_all(image_path.parent().unwrap()).unwrap();
    fs::write(&image_path, &bytes).unwrap();
    fs::write(&movie_path, b"occupied").unwrap();
    let refused = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{}/retry", job["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    let conflict = site.task(refused, false).await;
    assert!(
        conflict["message"]
            .as_str()
            .unwrap()
            .contains("storage_conflict")
    );
    assert_eq!(fs::read(&movie_path).unwrap(), b"occupied");
    fs::remove_file(&movie_path).unwrap();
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
    assert_eq!(fs::read(&movie_path).unwrap(), movie);
}

#[tokio::test]
async fn deleting_a_live_photo_checks_the_remaining_original_if_either_is_missing() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let root = site.root.path().join("photos");
    for missing in ["mov", "png"] {
        site.task(site.upload(LIVE_PAIR, 202).await, true).await;
        let photo = &site.manifest().await["data"][0];
        let id = photo["id"].as_str().unwrap();
        let image = root.join(original_key(id, "png"));
        let movie = root.join(original_key(id, "mov"));
        let absent = root.join(original_key(id, missing));
        fs::remove_file(&absent).unwrap();
        site.task(site.batch("rebuild", id).await, false).await;
        assert_eq!(site.get("/api/admin/summary").await["missing"], 1);

        // A replacement at the missing path must block deletion of both.
        fs::write(&absent, b"unrelated").unwrap();
        let refused = site.task(site.batch("delete", id).await, false).await;
        assert!(refused["message"].as_str().unwrap().starts_with("changed"));
        assert!(image.exists() && movie.exists());
        assert_eq!(fs::read(&absent).unwrap(), b"unrelated");

        fs::remove_file(&absent).unwrap();
        let retry = format!("{STUDIO}jobs/{}/retry", refused["id"].as_str().unwrap());
        site.task(site.data("POST", &retry, Value::Null, 200).await, true)
            .await;
        assert!(!image.exists() && !movie.exists());
        assert_eq!(site.get("/api/admin/summary").await["missing"], 0);
        for dir in ["thumbnails", "previews"] {
            assert_eq!(shard_file_count(&root.join(dir)), 0);
        }
    }
}

#[tokio::test]
async fn companion_video_uses_byte_ranges() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let movie = QUICKTIME_HEADER;
    let job = site
        .upload(&[("live.MOV", movie), ("live.JPG", &bytes)], 202)
        .await;
    site.task(job, true).await;
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    assert_eq!(p["video"]["type"], "live-photo");
    site.assert_media_keys(p["id"].as_str().unwrap(), "jpg", Some(("mov", movie)))
        .await;
    let path = p["video"]["videoUrl"].as_str().unwrap();
    let (headers, part) = site
        .request("GET", path, &[("range", "bytes=-8")], vec![], 206)
        .await;
    assert_eq!(headers[header::CONTENT_TYPE], "video/quicktime");
    assert_eq!(part, movie[movie.len() - 8..]);
    site.batch("remove", p["id"].as_str().unwrap()).await;
    site.task(site.batch("delete", p["id"].as_str().unwrap()).await, true)
        .await;
    let id = p["id"].as_str().unwrap();
    assert_eq!(p["video"]["s3Key"], format!("{id}.mov"));
    assert!(
        !site
            .root
            .path()
            .join("photos")
            .join(original_key(id, "mov"))
            .exists()
    );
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
    let upload = site
        .upload(&[("city.jpg", &bytes), ("city.MOV", QUICKTIME_HEADER)], 202)
        .await;
    site.task(upload, true).await;
    let duplicate = site
        .upload_tags(
            &["Duplicate"],
            &[("other.jpg", &bytes), ("other.mov", QUICKTIME_HEADER)],
            202,
        )
        .await;
    let result = site.task(duplicate, true).await;
    assert_eq!(result["duplicates"], 1);
    assert_eq!(result["addedTags"], 1);
    let id = site.manifest().await["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(store.exists(&original_key(&id, "jpg")).await.unwrap());
    site.assert_media_keys(&id, "jpg", Some(("mov", QUICKTIME_HEADER)))
        .await;
    assert_eq!(
        store
            .read(&original_key(&id, "mov"))
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        QUICKTIME_HEADER
    );
    assert!(!store.exists("city.jpg").await.unwrap());
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    let rev = p["thumbnailUrl"]
        .as_str()
        .unwrap()
        .split_once("?v=")
        .unwrap()
        .1;
    for (dir, url) in [("thumbnails", "thumbnailUrl"), ("previews", "ogImageUrl")] {
        let key = derivative_key(dir, rev);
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
    assert!(store.list("uploads/").await.unwrap().is_empty());
    assert!(store.list(".kura/").await.unwrap().is_empty());
    for path in [
        "data/cache",
        "photos/thumbnails",
        "photos/previews",
        "photos/旅行 Test",
    ] {
        assert!(!site.root.path().join(path).exists());
    }
    for dir in ["data/staging", "photos/uploads"] {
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
        assert!(!store.exists(&derivative_key(dir, rev)).await.unwrap());
    }
    site.batch("remove", id).await;
    site.task(site.batch("delete", id).await, true).await;
    assert_eq!(site.manifest().await["data"], json!([]));
    assert!(
        store
            .list_with("")
            .recursive(true)
            .await
            .unwrap()
            .is_empty()
    );

    let pair = LIVE_PAIR;
    site.task(site.upload(pair, 202).await, true).await;
    let photo = &site.manifest().await["data"][0];
    let id = photo["id"].as_str().unwrap();
    store.delete(&original_key(id, "mov")).await.unwrap();
    site.task(site.batch("rebuild", id).await, false).await;
    site.task(site.batch("delete", id).await, true).await;
    assert!(!store.exists(&original_key(id, "png")).await.unwrap());
    assert_eq!(site.get("/api/admin/summary").await["missing"], 0);

    // The S3 copy can succeed even if the database never records "stored".
    for partial in [true, false] {
        let failed = interrupt_original_store(&site, pair).await;
        let url = format!("{STUDIO}jobs/{}", failed["id"].as_str().unwrap());
        let items = site.get(&format!("{url}/files")).await;
        let id = items[0]["photoId"].as_str().unwrap();
        let image = original_key(id, "png");
        let movie = original_key(id, "mov");
        assert!(store.exists(&image).await.unwrap());
        assert!(store.exists(&movie).await.unwrap());
        if partial {
            store.delete(&movie).await.unwrap();
        }
        site.request("DELETE", &url, &[], vec![], 204).await;
        assert!(store.list("uploads/").await.unwrap().is_empty());
        assert_eq!(store.exists(&image).await.unwrap(), !partial);
        if !partial {
            // Stop publication after reclaiming the pair. A retry must read
            // and verify the S3 object even for a same-length replacement.
            let db = kura::config::database(&site.root.path().join("data"))
                .await
                .unwrap();
            sqlx::query(
                "CREATE TRIGGER interrupt_index BEFORE INSERT ON photos
                         BEGIN SELECT raise(ABORT,'interrupted index'); END",
            )
            .execute(&db)
            .await
            .unwrap();
            let interrupted = site.task(site.upload(pair, 202).await, false).await;
            assert_eq!(interrupted["kind"], "process");
            sqlx::query("DROP TRIGGER interrupt_index")
                .execute(&db)
                .await
                .unwrap();
            db.close().await;
            let mut changed = QUICKTIME_HEADER.to_vec();
            *changed.last_mut().unwrap() = 1;
            store.write(&movie, changed).await.unwrap();
            let retry = format!("{STUDIO}jobs/{}/retry", interrupted["id"].as_str().unwrap());
            let refused = site
                .task(site.data("POST", &retry, Value::Null, 200).await, false)
                .await;
            assert!(refused["message"].as_str().unwrap().starts_with("changed"));
            assert_eq!(site.manifest().await["data"], json!([]));
            store.write(&movie, QUICKTIME_HEADER).await.unwrap();
            site.task(site.data("POST", &retry, Value::Null, 200).await, true)
                .await;
            assert_eq!(site.manifest().await["data"][0]["id"], id);
            site.batch("remove", id).await;
            site.task(site.batch("delete", id).await, true).await;
        }
        assert!(
            store
                .list_with("")
                .recursive(true)
                .await
                .unwrap()
                .is_empty()
        );
    }

    let upload = site.upload(&[("damaged.jpg", b"damaged")], 202).await;
    let uploaded = site.wait_for_job(upload["id"].as_str().unwrap()).await;
    assert_eq!(uploaded["state"], "done");
    let failed = site.task(upload, false).await;
    assert_eq!(failed["kind"], "process");
    assert_eq!(
        store
            .read(
                site.job_path(&failed, 0, "jpg")
                    .await
                    .strip_prefix(site.root.path().join("photos"))
                    .unwrap()
                    .to_str()
                    .unwrap()
            )
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"damaged"
    );
    assert!(store.list("uploads/").await.unwrap().is_empty());
    assert_eq!(
        fs::read_dir(site.root.path().join("data/staging"))
            .unwrap()
            .count(),
        0
    );

    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{}/retry", failed["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    site.task(retry, false).await;
    assert_eq!(site.manifest().await["data"], json!([]));
}

#[tokio::test]
async fn restore_and_delete_recheck_external_changes() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let upload = site.upload(&[("river.jpg", &bytes)], 202).await;
    let filepath = site.job_path(&upload, 0, "jpg").await;
    site.task(upload, true).await;
    let manifest = site.manifest().await;
    let id = manifest["data"][0]["id"].as_str().unwrap();
    site.batch("remove", id).await;
    let modified = image_bytes(site.root.path(), true);
    fs::write(&filepath, &modified).unwrap();
    let job = site.task(site.batch("delete", id).await, false).await;
    assert!(job["message"].as_str().unwrap().starts_with("changed"));
    assert_eq!(fs::read(&filepath).unwrap(), modified);
    assert_eq!(site.batch("restore", id).await["needsRebuild"], 1);
    assert_eq!(site.manifest().await["data"], json!([]));
    site.task(site.batch("rebuild", id).await, false).await;
    assert_eq!(site.manifest().await["data"], json!([]));
    fs::write(&filepath, &bytes).unwrap();
    site.task(site.batch("rebuild", id).await, true).await;
    assert_eq!(site.manifest().await["data"][0]["width"], 224);
    let retry = format!("/api/admin/jobs/{}/retry", job["id"].as_str().unwrap());
    let task = site.data("POST", &retry, Value::Null, 200).await;
    let job = site.task(task, false).await;
    assert!(job["message"].as_str().unwrap().starts_with("published"));
    assert_eq!(fs::read(&filepath).unwrap(), bytes);
    site.batch("remove", id).await;
    fs::remove_file(&filepath).unwrap();
    assert_eq!(site.batch("restore", id).await["needsRebuild"], 1);
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
}

#[tokio::test]
async fn failed_batch_retries_only_unfinished_photos() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let bytes = image_bytes(site.root.path(), false);
    let other = [bytes.as_slice(), b"tail"].concat();
    let batch = uuid::Uuid::new_v4().simple().to_string();
    site.slot(&batch, 0, &[("one.jpg", &bytes)]).await;
    let job = site
        .slot(
            &batch,
            1,
            &[("two.jpg", &bytes), ("two.mov", b"bad header")],
        )
        .await;
    site.slot(&batch, 2, &[("three.jpg", &other)]).await;
    let before_retry = site.wait_for_batch(&batch, false).await;
    assert_eq!(before_retry["total"], 3);
    assert_eq!(before_retry["results"].as_object().unwrap().len(), 2);
    let id = job["id"].as_str().unwrap();
    let status = format!("{STUDIO}uploads/{batch}");
    assert_eq!(
        site.get(&status).await["pending"],
        json!({"1":{"state":"failed","phase":"upload","jobId":id,"error":"bad_video"}})
    );
    let staging = site.root.path().join("photos/uploads");
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 2);
    assert!(staging.join(format!("{id}-1")).is_file());
    assert_eq!(
        fs::read_dir(site.root.path().join("data/staging"))
            .unwrap()
            .count(),
        0
    );
    let before = site.manifest().await;
    assert_eq!(before["data"][0]["title"], "three");
    assert_eq!(before["data"][1]["title"], "one");
    let untouched = &before["data"][0];
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{}", untouched["id"].as_str().unwrap()),
        json!({"title":"New","tags":[],"description":""}),
        204,
    )
    .await;
    // Simulate repair of a transiently corrupted staged video.
    fs::write(staging.join(format!("{id}-1")), QUICKTIME_HEADER).unwrap();
    let db = kura::config::database(&site.root.path().join("data"))
        .await
        .unwrap();
    use sha2::{Digest, Sha256};
    sqlx::query("UPDATE job_files SET video_checksum=? WHERE job_id=? AND idx=0")
        .bind(hex::encode(Sha256::digest(QUICKTIME_HEADER)))
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    let retry = site
        .data(
            "POST",
            &format!("{STUDIO}jobs/{id}/retry"),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(retry["id"], id);
    let result = site.wait_for_batch(&batch, true).await;
    assert_eq!(result["results"].as_object().unwrap().len(), 3);
    assert_eq!(site.get(&status).await["state"], "done");
    assert_eq!(site.get(&status).await["pending"], json!({}));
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
    let upload = site.upload(&[("motion.jpg", &embedded)], 202).await;
    site.task(upload, true).await;
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    site.assert_media_keys(p["id"].as_str().unwrap(), "jpg", None)
        .await;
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
        .upload(&[("both.jpg", &embedded), ("both.mp4", movie)], 202)
        .await;
    let error = site.task(conflict, false).await;
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("video_conflict")
    );
    assert_eq!(error["kind"], "process");
    assert_eq!(
        fs::read(site.job_path(&error, 0, "jpg").await).unwrap(),
        embedded
    );
    assert_eq!(
        fs::read(site.job_path(&error, 0, "mp4").await).unwrap(),
        movie
    );
    fs::write(dir.join("live.mp4"), b"do not replace").unwrap();
    let upload = site
        .upload(&[("live.jpg", &bytes), ("live.mp4", movie)], 202)
        .await;
    site.task(upload, true).await;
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
    let request = site.upload(&[("pic.jpg", &bytes)], 202).await;
    site.task(request, true).await;
    let manifest = site.manifest().await;
    let path = site.root.path().join("photos/nested");
    let moved = site.root.path().join("moved");
    fs::rename(&path, &moved).unwrap();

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
    let error = site.upload(&[("copy.jpg", &bytes)], 502).await;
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
    site.task(
        site.batch("rebuild", manifest["data"][0]["id"].as_str().unwrap())
            .await,
        false,
    )
    .await;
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
    site.task(site.upload(&[("photo.webp", &webp)], 202).await, true)
        .await;
    let result = site
        .task(site.upload(&[("mismatch.png", &jpg)], 202).await, false)
        .await;
    for bad in [
        (
            "mismatch.avif",
            include_bytes!("fixtures/ten-bit.heic").as_slice(),
        ),
        (
            "mismatch.heic",
            include_bytes!("fixtures/rotated.avif").as_slice(),
        ),
    ] {
        let failure = site.task(site.upload(&[bad], 202).await, false).await;
        assert_eq!(failure["message"], "bad_image");
    }
    let manifest = site.manifest().await;
    assert_eq!(manifest["data"].as_array().unwrap().len(), 1);
    assert_eq!(manifest["data"][0]["format"], "WEBP");
    assert_eq!(manifest["data"][0]["exif"]["Make"], "Kura");
    assert_eq!(result["kind"], "process");
    let file = site.job_path(&result, 0, "png").await;
    assert_eq!(fs::read(&file).unwrap(), jpg);
    // Correcting a filename resumes the failed processor without requiring
    // dismissal and preserves the previous upload's tags and storage key.
    let corrected = site
        .upload_tags(&["Fixed"], &[("correct.jpg", &jpg)], 202)
        .await;
    let status = site
        .wait_for_batch(corrected["id"].as_str().unwrap(), true)
        .await;
    assert_eq!(status["duplicates"], 1);
    assert_eq!(
        site.wait_for_job(result["id"].as_str().unwrap()).await["state"],
        "done"
    );
    assert_eq!(site.manifest().await["data"].as_array().unwrap().len(), 2);
    let fixed = site.get("/api/admin/photos?search=correct.jpg").await;
    assert_eq!(fixed["items"][0]["tags"], json!(["Color", "Fixed"]));
    let photo = &site.get("/api/admin/photos?search=correct.jpg").await["items"][0];
    assert_eq!(photo["format"], "JPG");
    assert_eq!(file.file_stem().unwrap().to_str().unwrap(), photo["id"]);
    assert!(file.is_file() && !file.with_extension("jpg").exists());
    let (headers, body) = site
        .request(
            "GET",
            photo["originalUrl"].as_str().unwrap(),
            &[],
            vec![],
            200,
        )
        .await;
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(body, jpg);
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
    let hif = [heic.as_slice(), b"\x00\x00\x00\x08free"].concat();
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
        ("photo.HIF", &hif, "image/heif"),
        ("photo.gif", &gif, "image/gif"),
    ];
    let batch = uuid::Uuid::new_v4().simple().to_string();
    for (i, &(name, bytes, _)) in cases.iter().enumerate() {
        site.slot(&batch, i, &[(name, bytes)]).await;
    }
    site.wait_for_batch(&batch, true).await;
    let manifest = site.manifest().await;
    let photos = manifest["data"].as_array().unwrap();
    assert_eq!(photos.len(), cases.len());
    let items = site.get("/api/admin/photos").await;
    for &(name, bytes, mime) in cases {
        let found = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["originalName"] == name)
            .unwrap();
        let p = photos.iter().find(|p| p["id"] == found["id"]).unwrap();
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
#[tokio::test]
async fn duplicates_merge_only_new_tags_and_never_republish() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let batch = uuid::Uuid::new_v4().simple().to_string();
    site.slot(&batch, 0, &[("2025-03-08_Sea.PNG", image)]).await;
    site.slot(&batch, 1, &[("renamed.png", image)]).await;
    let state = site.wait_for_batch(&batch, true).await;
    assert_eq!(state["state"], "done");
    assert_eq!(state["duplicates"], 1);
    assert_eq!(state["results"]["0"]["state"], "done");
    assert_eq!(state["results"]["1"]["state"], "duplicate");
    let manifest = site.manifest().await;
    let p = &manifest["data"][0];
    let id = p["id"].as_str().unwrap();
    assert_eq!(state["results"]["1"]["photoId"], id);
    assert_eq!(id.len(), 32);
    assert_eq!(&id[12..13], "4");
    assert_eq!(p["title"], "Sea");
    assert_eq!(p["dateTaken"], "2025-03-08T00:00:00Z");
    assert_eq!(p["s3Key"], format!("{id}.png"));
    assert_eq!(p["tags"], json!(["Color"]));
    let root = site.root.path().join("photos");
    let path = root.join(original_key(id, "png"));
    assert_eq!(fs::read(&path).unwrap(), image);
    assert!(!root.join("2025-03-08_Sea.PNG").exists());
    site.data(
        "PATCH",
        &format!("{STUDIO}photos/{id}"),
        json!({"title":"Edited","description":"Retained","tags":["青","Sea"]}),
        204,
    )
    .await;
    let other = site
        .upload_tags(
            &[" 青 ", "Sea", "Lake", "Lake"],
            &[("renamed.png", image)],
            202,
        )
        .await;
    let result = site.task(other.clone(), true).await;
    assert_eq!(result["kind"], "upload");
    assert_eq!(result["duplicates"], 1);
    assert_eq!(result["addedTags"], 1);
    let batch = other["id"].as_str().unwrap();
    let status = site.get(&format!("{STUDIO}uploads/{batch}")).await;
    assert_eq!(status["state"], "done");
    assert_eq!(status["pending"], json!({}));
    assert_eq!(
        status["results"]["0"],
        json!({"photoId":id,"state":"duplicate","addedTags":1})
    );
    let files = site.get(&format!("{STUDIO}jobs/{batch}/files")).await;
    assert_eq!(files[0]["name"], "renamed.png");
    assert_eq!(files[0]["state"], "duplicate");
    let after = site.manifest().await;
    assert_eq!(after["data"].as_array().unwrap().len(), 1);
    assert_eq!(after["data"][0]["tags"], json!(["青", "Sea", "Lake"]));
    assert_eq!(after["data"][0]["title"], "Edited");
    assert_eq!(after["data"][0]["description"], "Retained");
    assert_eq!(after["data"][0]["thumbnailUrl"], p["thumbnailUrl"]);
    let listing = site.get("/api/admin/photos?search=2025-03-08").await;
    assert_eq!(listing["items"][0]["originalName"], "2025-03-08_Sea.PNG");
    for response in [&listing, &after, &files, &status] {
        assert!(!response.to_string().contains("originals/"));
    }
    site.batch("remove", id).await;
    site.task(
        site.upload_tags(&["Hidden"], &[("other.png", image)], 202)
            .await,
        true,
    )
    .await;
    assert_eq!(site.manifest().await["data"], json!([]));
    let hidden = site
        .get("/api/admin/photos?status=removed&tag=Hidden")
        .await;
    assert_eq!(hidden["items"][0]["id"], id);
    assert_eq!(shard_file_count(&root.join("thumbnails")), 1);
    assert_eq!(fs::read_dir(root.join("uploads")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(root.join("originals")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    site.task(site.batch("delete", id).await, true).await;
    assert!(!path.exists());
    site.task(site.upload(&[("new.png", image)], 202).await, true)
        .await;
    assert_ne!(site.manifest().await["data"][0]["id"], id);
}

#[tokio::test]
async fn same_names_and_concurrent_requests_get_one_photo_per_content() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let one = image_bytes(site.root.path(), false);
    let two = image_bytes(site.root.path(), true);
    let a = [("same.jpg", one.as_slice()), ("same.jpg", two.as_slice())];
    let b = [("copy.jpg", one.as_slice())];
    let (first, second, other) = tokio::join!(
        site.upload_tags(&["A"], &a[..1], 202),
        site.upload_tags(&["A"], &a[1..], 202),
        site.upload_tags(&["B"], &b, 202)
    );
    site.task(first, true).await;
    site.task(second, true).await;
    site.task(other, true).await;
    let listing = site.get("/api/admin/photos?tag=A").await;
    let entries = listing["items"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_ne!(entries[0]["id"], entries[1]["id"]);
    let tagged = site.get("/api/admin/photos?tag=B").await;
    assert_eq!(tagged["items"].as_array().unwrap().len(), 1);
    let tasks = site.get("/api/admin/jobs").await;
    assert_eq!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .filter(|j| j["kind"] == "process")
            .map(|j| j["total"].as_u64().unwrap())
            .sum::<u64>(),
        2
    );
    let batch = uuid::Uuid::new_v4().simple().to_string();
    site.slot(&batch, 0, &a[..1]).await;
    site.slot(&batch, 1, &a[1..]).await;
    let result = site.wait_for_batch(&batch, true).await;
    assert_eq!(result["duplicates"], 2);
    let ambiguous = site
        .upload(
            &[
                ("same.jpg", &one),
                ("same.jpg", &two),
                ("same.mov", QUICKTIME_HEADER),
            ],
            400,
        )
        .await;
    assert_eq!(ambiguous["error"], "bad_upload");
}

#[tokio::test]
async fn tag_manager_merges_associations_and_preserves_edits_across_rebuilds() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let photo = include_bytes!("fixtures/stripes.png");
    let other = include_bytes!("fixtures/stripes.webp");
    site.task(
        site.upload_tags(&["Trip", "Blue"], &[("a.png", photo)], 202)
            .await,
        true,
    )
    .await;
    site.task(
        site.upload_tags(&["Trip"], &[("b.webp", other)], 202).await,
        true,
    )
    .await;
    let b = site.get("/api/admin/photos?search=b.webp").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    site.batch("remove", &b).await;
    let before = site.manifest().await;
    let tags = "/api/admin/tags";
    site.data("POST", tags, json!({"name":"  雪 "}), 204).await;
    site.data("POST", tags, json!({"name":"雪"}), 409).await;
    site.data("POST", tags, json!({"name":" "}), 400).await;
    let rows = site.get(tags).await;
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(rows[0]["name"], "Blue");
    assert_eq!(rows[1]["name"], "Trip");
    assert_eq!(rows[1]["count"], 2);
    assert_eq!(rows[1]["visible"], 1);
    assert_eq!(rows[1]["removed"], 1);
    assert_eq!(rows[2]["count"], 0);
    let blue = format!("{tags}/{}", rows[0]["id"]);
    let trip = format!("{tags}/{}", rows[1]["id"]);
    site.data("PATCH", &trip, json!({"name":"Blue"}), 409).await;
    site.data("PATCH", &trip, json!({"name":"Travel"}), 204)
        .await;
    assert_eq!(
        site.manifest().await["data"][0]["tags"],
        json!(["Travel", "Blue"])
    );
    site.data(
        "POST",
        &format!("{trip}/merge"),
        json!({"targetId":rows[1]["id"]}),
        400,
    )
    .await;
    site.data(
        "POST",
        &format!("{trip}/merge"),
        json!({"targetId":rows[0]["id"]}),
        204,
    )
    .await;
    assert_eq!(site.manifest().await["data"][0]["tags"], json!(["Blue"]));
    assert_eq!(site.get(tags).await[0]["count"], 2);
    assert_eq!(
        site.get("/api/admin/photos?status=removed&tag=Blue").await["items"][0]["id"],
        b
    );
    assert_eq!(
        site.get("/api/admin/photos?search=Travel").await["items"],
        json!([])
    );
    assert_eq!(
        site.manifest().await["data"][0]["thumbnailUrl"],
        before["data"][0]["thumbnailUrl"]
    );
    site.data(
        "PUT",
        "/api/admin/storage",
        json!({"driver":"local","prefix":"other"}),
        204,
    )
    .await;
    assert_eq!(site.get(tags).await, json!([]));
    site.request("DELETE", &blue, &[], vec![], 404).await;
    site.data("POST", tags, json!({"name":"Blue"}), 204).await;
    let foreign = site.get(tags).await[0]["id"].clone();
    site.data("PUT", "/api/admin/storage", json!({"driver":"local"}), 204)
        .await;
    site.data(
        "POST",
        &format!("{blue}/merge"),
        json!({"targetId":foreign}),
        404,
    )
    .await;
    site.request("DELETE", &blue, &[], vec![], 204).await;
    assert_eq!(site.get(tags).await.as_array().unwrap().len(), 1);
    assert_eq!(site.manifest().await["data"][0]["tags"], json!([]));
    site.batch("restore", &b).await;
    assert_eq!(site.rebuild().await["total"], 2);
    let photos = site.manifest().await;
    assert_eq!(photos["data"].as_array().unwrap().len(), 2);
    assert!(
        photos["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["tags"] == json!([]))
    );
}

#[tokio::test]
async fn live_photo_identity_includes_both_files_in_any_order() {
    let mut site = Site::new().await;
    site.sign_in(true).await;
    let image = include_bytes!("fixtures/stripes.png");
    let movie = QUICKTIME_HEADER;
    let changed = [movie, b"other"].concat();
    let batch = uuid::Uuid::new_v4().simple().to_string();
    site.slot(&batch, 0, &[("still.png", image)]).await;
    site.slot(&batch, 2, &[("one.MOV", movie), ("one.PNG", image)])
        .await;
    site.slot(&batch, 3, &[("two.png", image), ("two.mp4", movie)])
        .await;
    site.slot(&batch, 1, &[("three.png", image), ("three.mov", &changed)])
        .await;
    let status = site.wait_for_batch(&batch, true).await;
    assert_eq!(status["duplicates"], 1);
    assert_eq!(
        status["results"]["3"]["photoId"],
        status["results"]["2"]["photoId"]
    );
    assert_eq!(status["results"]["3"]["state"], "duplicate");
    assert_eq!(status["results"].as_object().unwrap().len(), 4);
    let pair = site
        .upload(&[("different.png", image), ("different.mov", movie)], 202)
        .await;
    assert_eq!(site.task(pair, true).await["duplicates"], 1);
    let photos = site.manifest().await;
    assert_eq!(photos["data"].as_array().unwrap().len(), 3);
    assert!(!photos.to_string().contains("originals/"));
    assert_eq!(site.rebuild().await["total"], 3);
    let physical = site.root.path().join("photos/originals");
    assert_eq!(
        fs::read_dir(physical)
            .unwrap()
            .map(|dir| fs::read_dir(dir.unwrap().path()).unwrap().count())
            .sum::<usize>(),
        5
    );
    let id = status["results"]["2"]["photoId"].as_str().unwrap();
    let video = site
        .root
        .path()
        .join("photos")
        .join(original_key(id, "mov"));
    fs::write(&video, &changed).unwrap();
    let failed = site.task(site.batch("rebuild", id).await, false).await;
    assert!(failed["message"].as_str().unwrap().starts_with("changed"));
    assert_eq!(site.get("/api/admin/summary").await["missing"], 1);
    fs::write(&video, movie).unwrap();
    site.task(site.batch("rebuild", id).await, true).await;
    assert_eq!(site.get("/api/admin/summary").await["missing"], 0);
}
