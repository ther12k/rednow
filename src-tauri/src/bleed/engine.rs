use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::watch;

pub(super) const NAME: &str = "Synthetic card";
pub(super) const INITIAL_FILL: &str = "#126C7A";
const MAX_ARCHIVE: usize = 256 * 1024;
const MAX_PNG: usize = 64 * 1024;
const MAX_JSON: usize = 8 * 1024;
#[cfg(target_os = "linux")]
const MAX_WIRE: usize = (MAX_ARCHIVE + MAX_PNG + 3 * MAX_JSON) * 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(super) struct Fill(String);

impl Fill {
    pub fn parse(value: &str) -> Result<Self, String> {
        if value.len() == 7
            && value.starts_with('#')
            && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        {
            Ok(Self(value.to_ascii_uppercase()))
        } else {
            Err("Expected a six-digit hex color".into())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub(super) struct Archive {
    bytes: Vec<u8>,
    node: String,
    pub fill: Fill,
}

#[derive(Clone, Serialize)]
pub(super) struct Inspection {
    pub digest: String,
    pub png: String,
}

const CREATE: &str = r#"
    /app/bleed new fixture.bleed --sample empty >/dev/null
    /app/bleed --file fixture.bleed exec --renderer cpu node.create "$1" > create.json
    base64 -w0 create.json; printf '\n'
    base64 -w0 fixture.bleed; printf '\n'
"#;
const READ: &str = r#"
    cat > fixture.bleed
    /app/bleed --file fixture.bleed exec --renderer cpu doc.info > info.json
    /app/bleed --file fixture.bleed exec --renderer cpu node.get "$1" > node.json
    /app/bleed --file fixture.bleed render --node "$2" --renderer cpu -o preview.png >/dev/null
    for file in info.json node.json preview.png; do
        base64 -w0 "$file"; printf '\n'
    done
"#;
const EDIT: &str = r#"
    cat > fixture.bleed
    /app/bleed --file fixture.bleed exec --renderer cpu style.set_fill "$1" >/dev/null
    /app/bleed --file fixture.bleed exec --renderer cpu node.get "$2" > node.json
    base64 -w0 node.json; printf '\n'
    base64 -w0 fixture.bleed; printf '\n'
"#;

#[derive(Deserialize)]
struct Reply<T> {
    ok: bool,
    result: T,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

#[derive(Deserialize)]
struct Doc {
    digest: String,
    page_count: u32,
    pages: Vec<Page>,
}

#[derive(Deserialize)]
struct Page {
    id: String,
    children: u32,
}

#[derive(Deserialize)]
struct InspectedNode {
    id: String,
    node: Node,
    children: Vec<String>,
}

#[derive(Deserialize)]
struct Node {
    name: String,
    kind: String,
    parent: String,
    w: f64,
    h: f64,
    x: f64,
    y: f64,
    fills: Vec<Paint>,
}

#[derive(Deserialize)]
struct Paint {
    kind: Option<String>,
    color: String,
}

fn protocol<T: DeserializeOwned>(line: &str) -> Result<T, String> {
    let data = decode(line, MAX_JSON)?;
    let reply: Reply<T> = serde_json::from_slice(&data).map_err(|_| "Unexpected Bleed JSON")?;
    if !reply.ok {
        return Err("Bleed operation failed".into());
    }
    Ok(reply.result)
}

fn decode(line: &str, limit: usize) -> Result<Vec<u8>, String> {
    if line.len() > limit.div_ceil(3) * 4 {
        return Err("Bleed output exceeded its limit".into());
    }
    let bytes = STANDARD
        .decode(line)
        .map_err(|_| "Invalid Bleed output encoding")?;
    if bytes.is_empty() || bytes.len() > limit {
        return Err("Invalid Bleed output size".into());
    }
    Ok(bytes)
}

fn records<const N: usize>(wire: &[u8]) -> Result<[&str; N], String> {
    let text = std::str::from_utf8(wire).map_err(|_| "Unexpected Bleed response")?;
    text.strip_suffix('\n')
        .ok_or("Incomplete Bleed response")?
        .splitn(N + 1, '\n')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Unexpected Bleed response fields".into())
}

fn archive(line: &str, node: String, fill: Fill) -> Result<Archive, String> {
    let bytes = decode(line, MAX_ARCHIVE)?;
    if !bytes.starts_with(b"PK\x03\x04")
        || node.is_empty()
        || node.len() > 64
        || !node
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
    {
        return Err("Invalid synthetic Bleed archive".into());
    }
    Ok(Archive { bytes, node, fill })
}

fn validate_node(inspected: &InspectedNode, id: &str, fill: &Fill) -> Result<(), String> {
    let n = &inspected.node;
    if inspected.id != id
        || !inspected.children.is_empty()
        || n.name != NAME
        || n.kind != "rect"
        || (n.x, n.y, n.w, n.h) != (0.0, 0.0, 128.0, 80.0)
        || n.fills.len() != 1
        || !matches!(n.fills[0].kind.as_deref(), None | Some("solid"))
        || Fill::parse(&n.fills[0].color)? != *fill
    {
        return Err("Reopened node does not match the expected synthetic card".into());
    }
    Ok(())
}

pub(super) async fn create(image: &str, cancel: &watch::Receiver<bool>) -> Result<Archive, String> {
    let command = json!({
        "kind": "rect", "name": NAME, "x": 0, "y": 0, "w": 128, "h": 80, "fill": INITIAL_FILL
    });
    let wire = run(image, CREATE, &[&command.to_string()], &[], cancel.clone()).await?;
    let [created, bytes] = records(&wire)?;
    archive(
        bytes,
        protocol::<Created>(created)?.id,
        Fill::parse(INITIAL_FILL)?,
    )
}

pub(super) async fn inspect(
    image: &str,
    archive: &Archive,
    cancel: &watch::Receiver<bool>,
) -> Result<Inspection, String> {
    let id = json!({ "id": archive.node });
    let wire = run(
        image,
        READ,
        &[&id.to_string(), &archive.node],
        &archive.bytes,
        cancel.clone(),
    )
    .await?;
    let [doc, node, png] = records(&wire)?;
    let doc: Doc = protocol(doc)?;
    let node: InspectedNode = protocol(node)?;
    validate_node(&node, &archive.node, &archive.fill)?;
    if doc.page_count != 1
        || doc.pages.len() != 1
        || doc.pages[0].children != 1
        || doc.pages[0].id != node.node.parent
        || doc.digest.len() != 64
        || !doc.digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Unexpected synthetic Bleed document metadata".into());
    }
    let decoded = decode(png, MAX_PNG)?;
    if !decoded
        .starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x80\x00\x00\x00\x50")
    {
        return Err("Unexpected Bleed preview dimensions".into());
    }
    Ok(Inspection {
        digest: doc.digest,
        png: format!("data:image/png;base64,{png}"),
    })
}

pub(super) async fn edit(
    image: &str,
    current: &Archive,
    fill: Fill,
    cancel: &watch::Receiver<bool>,
) -> Result<Archive, String> {
    let args = json!({ "id": current.node, "fill": fill });
    let id = json!({ "id": current.node });
    let wire = run(
        image,
        EDIT,
        &[&args.to_string(), &id.to_string()],
        &current.bytes,
        cancel.clone(),
    )
    .await?;
    let [node, bytes] = records(&wire)?;
    validate_node(&protocol(node)?, &current.node, &fill)?;
    archive(bytes, current.node.clone(), fill)
}

pub(super) fn valid_image(image: &str) -> bool {
    image.strip_prefix("sha256:").is_some_and(|id| {
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[cfg(target_os = "linux")]
fn podman() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("/usr/bin/podman");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("CONTAINERS_CONF", "/dev/null")
        .current_dir("/")
        .args(["--remote=false", "--default-mounts-file=/dev/null"])
        .kill_on_drop(true);
    for name in ["HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}

#[cfg(target_os = "linux")]
async fn run(
    image: &str,
    script: &str,
    args: &[&str],
    input: &[u8],
    mut cancel: watch::Receiver<bool>,
) -> Result<Vec<u8>, String> {
    use std::{process::Stdio, time::Duration};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // SAFETY: geteuid has no pointer arguments and no side effects.
    if unsafe { libc::geteuid() } == 0 || !valid_image(image) {
        return Err("Bleed requires rootless Podman and an exact local image ID".into());
    }
    if *cancel.borrow() {
        return Err("Bleed operation cancelled".into());
    }
    let name = format!("rednow-bleed-{}", uuid::Uuid::new_v4().simple());
    let mut child = podman()
        .args([
            "run",
            "--name",
            &name,
            "--rm",
            "--interactive",
            "--pull=never",
            "--network=none",
            "--ipc=none",
            "--http-proxy=false",
            "--read-only",
            "--read-only-tmpfs=false",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--image-volume=ignore",
            "--systemd=false",
            "--no-healthcheck",
            "--log-driver=none",
            "--userns=private",
            "--user=65532:65532",
            "--tmpfs=/work:rw,nodev,nosuid,noexec,size=8m,mode=1777",
            "--workdir=/work",
            "--env=HOME=/work",
            "--env=TMPDIR=/work",
            "--memory=256m",
            "--memory-swap=256m",
            "--pids-limit=64",
            "--cpus=1",
            "--timeout=12",
            "--ulimit=fsize=1048576:1048576",
            "--entrypoint=/bin/sh",
            image,
            "-ec",
            script,
            "rednow-bleed",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start local Podman")?;
    let mut stdin = child.stdin.take().ok_or("Missing Bleed input pipe")?;
    let stdout = child.stdout.take().ok_or("Missing Bleed output pipe")?;
    let transfer = async {
        let send = async move {
            stdin
                .write_all(input)
                .await
                .map_err(|_| "Bleed input failed")
        };
        let receive = async move {
            let mut out = Vec::new();
            stdout
                .take((MAX_WIRE + 1) as u64)
                .read_to_end(&mut out)
                .await
                .map_err(|_| "Bleed output failed")?;
            if out.len() > MAX_WIRE {
                return Err("Bleed output exceeded its limit");
            }
            Ok(out)
        };
        let ((), bytes) = tokio::try_join!(send, receive)?;
        if !child
            .wait()
            .await
            .map_err(|_| "Bleed process failed")?
            .success()
        {
            return Err("Bleed failed; check the local image and rootless Podman configuration");
        }
        Ok(bytes)
    };
    let result = tokio::select! {
        _ = cancel.wait_for(|value| *value) => Err("Bleed operation cancelled"),
        result = tokio::time::timeout(Duration::from_secs(18), transfer) => {
            result.unwrap_or(Err("Bleed operation timed out"))
        }
    };
    if result.is_err() {
        // Dropping kills and reaps the CLI; the separate cleanup covers its container.
        drop(child);
        let mut cleanup = podman();
        cleanup
            .args(["rm", "--ignore", "--force", "--time=0", &name])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = tokio::time::timeout(Duration::from_secs(3), cleanup.status()).await;
    }
    result.map_err(str::to_owned)
}

#[cfg(not(target_os = "linux"))]
async fn run(
    _: &str,
    _: &str,
    _: &[&str],
    _: &[u8],
    _: watch::Receiver<bool>,
) -> Result<Vec<u8>, String> {
    Err("The Bleed synthetic slice requires Linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_rejects_extra_records_oversized_output_and_wrong_nodes() {
        assert!(records::<2>(b"one\ntwo\nextra\n").is_err());
        assert!(records::<2>(b"one\ntwo").is_err());
        assert!(decode(&STANDARD.encode(vec![0; MAX_PNG + 1]), MAX_PNG).is_err());
        let node = json!({
            "ok": true,
            "result": {"id": "n_1:2", "children": [], "node": {
                "name": NAME, "kind": "rect", "parent": "n_1:1", "x": 0, "y": 0,
                "w": 128, "h": 80, "fills": [{"color": INITIAL_FILL}]
            }}
        });
        let observed = protocol(&STANDARD.encode(node.to_string())).unwrap();
        assert!(validate_node(&observed, "n_1:2", &Fill::parse(INITIAL_FILL).unwrap()).is_ok());
        assert!(validate_node(&observed, "n_1:3", &Fill::parse(INITIAL_FILL).unwrap()).is_err());
    }

    #[test]
    fn validates_only_local_image_ids_and_solid_hex_colors() {
        assert!(valid_image(&format!("sha256:{}", "0".repeat(64))));
        assert!(!valid_image("ghcr.io/anomalyco/bleed:latest"));
        assert!(!valid_image("f61633c2b807"));
        assert!(Fill::parse("#126c7a").is_ok());
        assert!(Fill::parse("#126c7a; echo").is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires the pinned local Bleed image and rootless Podman"]
    async fn real_container_round_trip() {
        let image = std::env::var("REDNOW_BLEED_IMAGE_ID").unwrap();
        // A closed watch channel cancels the engine, even with a false value.
        let (_cancel_sender, cancel) = watch::channel(false);
        let original = create(&image, &cancel).await.unwrap();
        let inspected = inspect(&image, &original, &cancel).await.unwrap();
        let changed = edit(&image, &original, Fill::parse("#E78536").unwrap(), &cancel)
            .await
            .unwrap();
        let reopened = inspect(&image, &changed, &cancel).await.unwrap();
        assert_ne!(inspected.digest, reopened.digest);
        assert_ne!(inspected.png, reopened.png);
        let restored = inspect(&image, &original, &cancel).await.unwrap();
        assert_eq!(inspected.digest, restored.digest);
        assert_eq!(inspected.png, restored.png);
    }
}
