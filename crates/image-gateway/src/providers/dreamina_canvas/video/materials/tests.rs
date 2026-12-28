use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    time::Duration,
};

use image_cli_runtime::{VerifiedExecutable, WorkingDirectory};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use super::{Reference, register_material};
use crate::{media_inputs::MediaInputKind, providers::dreamina_canvas::CanvasCliConfig};

const FAKE_CANVAS: &[u8] = br#"#!/bin/sh
printf '%s %s\n' "$4" "$5" >> "$HOME/calls"
[ "$1" = --format=json ] && [ "$2" = --non-interactive ] &&
    [ "$3" = --profile=fixture ] && [ "$4" = resource ] || exit 99
action=$5
shift 5
IFS= read -r project < "$HOME/project"
IFS= read -r resource < "$HOME/resource"
for arg do
    case "$arg" in
        "--project-id=$project") project_match=1 ;;
        "--resource-id=$resource") resource_match=1 ;;
        "--type=image") media_match=1 ;;
        "--file=$PWD/reference.png") file_match=1 ;;
        *) exit 99 ;;
    esac
done
[ "$project_match" = 1 ] && [ "$resource_match" = 1 ] || exit 99
case "$action" in
    upload)
        [ "$#" = 4 ] && [ "$media_match" = 1 ] && [ "$file_match" = 1 ] || exit 99
        IFS= read -r code < "$HOME/upload-exit"
        printf "%s\n" "$resource" > "$HOME/material"
        if [ "$code" = timeout ]; then
            exec /bin/sleep 20
        fi
        /bin/cat "$HOME/upload-stdout"
        /bin/cat "$HOME/upload-stderr" >&2
        exit "$code"
        ;;
    get)
        [ "$#" = 2 ] && [ -f "$HOME/material" ] || exit 99
        IFS= read -r material < "$HOME/material"
        [ "$material" = "$resource" ] || exit 99
        /bin/cat "$HOME/get-stdout"
        /bin/cat "$HOME/get-stderr" >&2
        IFS= read -r code < "$HOME/get-exit"
        exit "$code"
        ;;
    *) exit 99 ;;
esac
"#;

struct Fixture {
    _root: tempfile::TempDir,
    config: CanvasCliConfig,
    workspace: WorkingDirectory,
    id: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let private_dir = |name| {
            let path = root.path().join(name);
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            WorkingDirectory::new_private(path).unwrap()
        };
        let executable = root.path().join("canvas");
        fs::write(&executable, FAKE_CANVAS).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o500)).unwrap();
        let config = CanvasCliConfig {
            executable: VerifiedExecutable::new_with_sha256(
                executable,
                Sha256::digest(FAKE_CANVAS).into(),
            )
            .unwrap(),
            workspace: private_dir("workspace"),
            state_dir: private_dir("state"),
            home: private_dir("home"),
            project_id: Uuid::new_v4(),
            oauth_profile: "fixture".to_owned(),
            wall_timeout: Duration::from_secs(1),
            termination_grace: Duration::from_millis(150),
            media: MediaInputKind::Video,
            execution_profile_id: Uuid::new_v4(),
            provider_account_id: Uuid::new_v4(),
            credential_sha256: "a".repeat(64),
        };
        let fixture = Self {
            workspace: private_dir("attempt"),
            id: Uuid::new_v4(),
            config,
            _root: root,
        };
        fs::write(fixture.workspace.path().join("reference.png"), b"fixture").unwrap();
        fixture.write("project", &format!("{}\n", fixture.config.project_id));
        fixture.write("resource", &format!("{}\n", fixture.id));
        fixture.write("upload-exit", "0\n");
        fixture.write("upload-stdout", "");
        fixture.write("upload-stderr", "");
        fixture.write("get-exit", "0\n");
        fixture.write("get-stdout", &fixture.get_receipt().to_string());
        fixture.write("get-stderr", "");
        fixture
    }

    fn upload_receipt(&self) -> Value {
        json!({
            "schemaVersion": "2",
            "ok": true,
            "data": {
                "resourceId": self.id,
                "sourceProjectId": self.config.project_id,
                "mediaType": "image"
            }
        })
    }

    fn get_receipt(&self) -> Value {
        json!({
            "schemaVersion": "2",
            "ok": true,
            "data": {
                "resourceId": self.id,
                "sourceProjectId": self.config.project_id,
                "type": "image",
                "status": "success",
                "source": "uploaded",
                "image": {"width": 960, "height": 540, "format": "png"}
            }
        })
    }

    fn write(&self, file: &str, data: &str) {
        fs::write(self.config.home.path().join(file), data).unwrap();
    }

    fn assert_calls(&self, expected: &str) {
        let log = self.config.home.path().join("calls");
        if expected.is_empty() {
            assert!(!log.exists(), "the CLI must not be launched");
        } else {
            assert_eq!(fs::read_to_string(log).unwrap(), expected);
        }
    }

    async fn register(&self, budget: Duration, upload_limit: Duration) -> Result<(), &'static str> {
        register_material(
            &self.config,
            &self.workspace,
            Reference {
                path: &self.workspace.path().join("reference.png"),
                id: self.id,
                kind: "image",
            },
            Instant::now() + budget,
            upload_limit,
        )
        .await
    }
}

const BUDGET: Duration = Duration::from_secs(90);
const UPLOAD_LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn matching_upload_uses_its_receipt_without_reading_or_submitting() {
    for explicit_project in [false, true] {
        let fixture = Fixture::new();
        let mut receipt = fixture.upload_receipt();
        if !explicit_project {
            receipt["data"]
                .as_object_mut()
                .unwrap()
                .remove("sourceProjectId");
        }
        fixture.write("upload-stdout", &receipt.to_string());
        assert_eq!(fixture.register(BUDGET, UPLOAD_LIMIT).await, Ok(()));
        fixture.assert_calls("resource upload\n");
    }
}

#[tokio::test]
async fn explicit_failure_or_contradictory_upload_never_queries_a_resource() {
    for code in ["11\n", "12\n", "13\n"] {
        let fixture = Fixture::new();
        fixture.write("upload-exit", code);
        fixture.write(
            "upload-stderr",
            r#"{"schemaVersion":"2","ok":false,"error":{"code":"NOT_ALLOWED"}}"#,
        );
        assert!(fixture.register(BUDGET, UPLOAD_LIMIT).await.is_err());
        fixture.assert_calls("resource upload\n");
    }

    for (field, value) in [
        ("resourceId", json!(Uuid::new_v4())),
        ("sourceProjectId", json!(Uuid::new_v4())),
        ("mediaType", json!("video")),
    ] {
        let fixture = Fixture::new();
        let mut receipt = fixture.upload_receipt();
        receipt["data"][field] = value;
        fixture.write("upload-stdout", &receipt.to_string());
        assert!(fixture.register(BUDGET, UPLOAD_LIMIT).await.is_err());
        fixture.assert_calls("resource upload\n");
    }
}

#[tokio::test]
async fn ambiguous_upload_checks_original_resource_once_without_submitting() {
    for (code, timeout) in [
        ("timeout\n", Duration::from_secs(3)),
        ("21\n", UPLOAD_LIMIT),
        ("0\n", UPLOAD_LIMIT),
    ] {
        let fixture = Fixture::new();
        fixture.write("upload-exit", code);
        assert_eq!(fixture.register(BUDGET, timeout).await, Ok(()));
        fixture.assert_calls("resource upload\nresource get\n");
    }
}

#[tokio::test]
async fn only_ready_and_bound_resources_can_resolve_an_ambiguous_upload() {
    for (field, value) in [
        ("resourceId", json!(Uuid::new_v4())),
        ("sourceProjectId", json!(Uuid::new_v4())),
        ("sourceProjectId", Value::Null),
        ("type", json!("video")),
        ("status", json!("running")),
        ("status", json!("failed")),
        ("status", json!("canceled")),
        ("source", json!("generated")),
        ("source", Value::Null),
    ] {
        let fixture = Fixture::new();
        fixture.write("upload-exit", "21\n");
        let mut receipt = fixture.get_receipt();
        if value.is_null() {
            receipt["data"].as_object_mut().unwrap().remove(field);
        } else {
            receipt["data"][field] = value;
        }
        fixture.write("get-stdout", &receipt.to_string());
        assert!(
            fixture.register(BUDGET, UPLOAD_LIMIT).await.is_err(),
            "ambiguous upload cannot accept {field} evidence: {receipt}"
        );
        fixture.assert_calls("resource upload\nresource get\n");
    }
}

#[tokio::test]
async fn failed_or_malformed_lookup_cannot_resolve_an_ambiguous_upload() {
    for (code, stdout, stderr) in [
        ("21\n", "", ""),
        ("0\n", "not-json", ""),
        (
            "2\n",
            "",
            r#"{"schemaVersion":"2","ok":false,"error":{"code":6,"message":"not found","diagnostics":{}}}"#,
        ),
    ] {
        let fixture = Fixture::new();
        fixture.write("upload-exit", "21\n");
        fixture.write("get-exit", code);
        fixture.write("get-stdout", stdout);
        fixture.write("get-stderr", stderr);
        assert!(fixture.register(BUDGET, UPLOAD_LIMIT).await.is_err());
        fixture.assert_calls("resource upload\nresource get\n");
    }
}

#[tokio::test]
async fn exhausted_budget_does_not_launch_any_cli_command() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .register(Duration::ZERO, UPLOAD_LIMIT)
            .await
            .is_err()
    );
    fixture.assert_calls("");
}

#[tokio::test]
async fn cli_wall_equal_to_total_budget_still_allows_upload_and_readback() {
    let mut fixture = Fixture::new();
    fixture.config.wall_timeout = BUDGET;
    fixture.write("upload-exit", "21\n");
    assert_eq!(fixture.register(BUDGET, UPLOAD_LIMIT).await, Ok(()));
    fixture.assert_calls("resource upload\nresource get\n");
}
