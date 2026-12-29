use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub deployment_id: Uuid,
    pub application_id: String,
    pub service_name: Option<String>,
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub volume_path: Option<String>,
    pub memory_mb: Option<i32>,
    pub memory_limit_mb: Option<i32>,
    pub replicas: Option<i32>,
    pub health_path: Option<String>,
    pub node: Option<String>,
}

impl Deployment {
    pub fn validate(&self) -> Result<()> {
        for (name, value) in &self.env {
            ensure!(
                !name.is_empty() && !name.contains(['=', '\0']),
                "environment variable name must be nonempty and contain neither = nor NUL"
            );
            ensure!(
                !value.contains('\0'),
                "environment variable value must not contain NUL"
            );
        }
        ensure!(
            !self.deployment_id.is_nil(),
            "deployment ID must not be nil"
        );
        validate_application_id(&self.application_id)?;
        if let Some(name) = &self.service_name {
            validate_hostname(name)?;
        }
        if let Some(path) = &self.volume_path {
            validate_volume_path(path)?;
        }
        if let Some(memory_mb) = self.memory_mb {
            ensure!(memory_mb >= 6, "memory must be at least 6 MB");
        }
        if let Some(memory_limit_mb) = self.memory_limit_mb {
            ensure!(
                self.memory_mb
                    .is_some_and(|memory_mb| memory_limit_mb >= memory_mb),
                "memory limit must be at least the application's memory"
            );
        }
        if let Some(replicas) = self.replicas {
            ensure!(replicas >= 1, "replicas must be at least 1");
            ensure!(
                replicas == 1 || self.volume_path.is_none(),
                "an application with a volume cannot have replicas"
            );
        }
        if let Some(node) = &self.node {
            validate_hostname(node)?;
            ensure!(
                self.volume_path.is_some(),
                "a dedicated node requires a volume"
            );
        }
        if let Some(path) = &self.health_path {
            ensure!(
                path.starts_with('/') && path.bytes().all(|byte| byte.is_ascii_graphic()),
                "health path must start with / and contain no spaces"
            );
            ensure!(
                self.env.contains_key("PORT"),
                "a health path requires the PORT environment variable"
            );
        }
        let (name, digest) = self
            .image
            .rsplit_once("@sha256:")
            .ok_or_else(|| anyhow::anyhow!("image must be pinned to a sha256 digest"))?;
        ensure!(
            !name.is_empty()
                && !name.contains(['@', '$'])
                && !name.chars().any(char::is_whitespace)
                && digest.len() == 64
                && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "image must be pinned to a sha256 digest"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Pending,
    Running,
    Deployed,
    Failed,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Deployed => "deployed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "deployed" => Self::Deployed,
            "failed" => Self::Failed,
            _ => anyhow::bail!("unknown stored job state"),
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentStatus {
    pub deployment_id: Uuid,
    pub application_id: String,
    pub state: JobState,
    pub image: String,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunningDeployment {
    pub deployment_id: Uuid,
    pub image: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationCrashes {
    pub application_id: String,
    pub running: bool,
    pub crashes: usize,
    pub exit_code: Option<i64>,
}

// Application IDs become Docker stack names; accept hosting CUIDs and existing UUIDs.
pub fn validate_application_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 63
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "application ID must contain 1-63 ASCII letters, digits, hyphens or underscores"
    );
    Ok(())
}

pub fn validate_volume_path(path: &str) -> Result<()> {
    let segments = path
        .strip_prefix('/')
        .map(|path| path.strip_suffix('/').unwrap_or(path));
    ensure!(
        segments.is_some_and(|segments| {
            segments.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
        }),
        "volume path must be an absolute container path other than /"
    );
    Ok(())
}

pub fn validate_hostname(hostname: &str) -> Result<()> {
    ensure!(
        hostname.len() <= 253
            && hostname.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }),
        "hostname must be a DNS name without a scheme, port, or path"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Deployment, validate_application_id, validate_hostname, validate_volume_path};

    #[test]
    fn accepts_worker_deployments_without_routing_settings() {
        let deployment: Deployment = serde_json::from_value(serde_json::json!({
            "deploymentId": "00000000-0000-4000-8000-000000000002",
            "applicationId": "worker",
            "image": format!("registry/worker@sha256:{}", "a".repeat(64)),
            "env": {},
        }))
        .unwrap();
        assert!(deployment.validate().is_ok());
    }

    #[test]
    fn validates_dns_hostnames() {
        assert!(validate_hostname("worker.example.com").is_ok());
        for hostname in [
            "",
            "https://example.com",
            "example.com:3000",
            "bad_name.example",
        ] {
            assert!(validate_hostname(hostname).is_err());
        }
    }

    #[test]
    fn validates_volume_paths() {
        for path in ["/data", "/var/lib/postgresql/data", "/var/lib/mysql/"] {
            assert!(validate_volume_path(path).is_ok());
        }
        for path in ["", "/", "data", "/data/../etc", "//data", "/a:/b", "/$HOME"] {
            assert!(validate_volume_path(path).is_err());
        }
    }

    #[test]
    fn accepts_hosting_ids_and_existing_uuids() {
        assert!(validate_application_id("cm123hostingservice").is_ok());
        assert!(validate_application_id("00000000-0000-4000-8000-000000000002").is_ok());
    }

    #[test]
    fn rejects_invalid_stack_names() {
        for id in ["", "a/b", "a b", "$(whoami)", &"a".repeat(64)] {
            assert!(validate_application_id(id).is_err());
        }
    }
}
