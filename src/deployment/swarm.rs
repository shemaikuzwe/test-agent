use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, process::Command, time};

use crate::response::ErrorCode;

use super::types::{Deployment, RunningDeployment, validate_application_id};

const DEPLOYMENT_LABEL: &str = "sl-runner.deployment-id";
const STARTUP_WINDOW_SECONDS: i64 = 10;

fn stack_spec(deployment: &Deployment) -> Value {
    let update_order = if deployment.volume_path.is_some() {
        "stop-first"
    } else {
        "start-first"
    };
    let mut spec = json!({
        "version": "3.8",
        "services": {
            "app": {
                "image": deployment.image,
                // Compose interprets dollars even in JSON input. Escape literal values.
                "environment": deployment.env.iter().map(|(name, value)| {
                    (name.clone(), value.replace('$', "$$"))
                }).collect::<std::collections::BTreeMap<_, _>>(),
                "labels": {
                    DEPLOYMENT_LABEL: deployment.deployment_id.to_string(),
                    "sl-runner.application-id": deployment.application_id.to_string()
                },
                "logging": {
                    "driver": "json-file",
                    "options": { "max-size": "10m", "max-file": "3" }
                },
                "networks": ["sl-proxy"],
                "deploy": {
                    "replicas": deployment.replicas.unwrap_or(1),
                    "restart_policy": { "condition": "any" },
                    "update_config": {
                        "parallelism": 1,
                        "order": update_order,
                        "failure_action": "rollback"
                    },
                    "rollback_config": { "parallelism": 1, "order": update_order }
                }
            }
        },
        "networks": { "sl-proxy": { "external": true } }
    });
    if let Some(name) = &deployment.service_name {
        spec["services"]["app"]["networks"] =
            json!({ "sl-proxy": { "aliases": [format!("{name}.internal")] } });
    }
    if let Some(path) = &deployment.volume_path {
        spec["services"]["app"]["volumes"] =
            json!([{ "type": "volume", "source": "data", "target": path }]);
        spec["volumes"] = json!({ "data": {} });
        spec["services"]["app"]["deploy"]["placement"] =
            json!({ "constraints": ["node.role == manager"] });
    }
    if let Some(memory_mb) = deployment.memory_mb {
        spec["services"]["app"]["deploy"]["resources"] =
            json!({ "limits": { "memory": format!("{memory_mb}M") } });
    }
    spec
}

pub(crate) async fn deploy(deployment: &Deployment) -> Result<()> {
    let stack = format!("sl-{}", deployment.application_id);
    let service_name = format!("{stack}_app");
    let spec = serde_json::to_vec(&stack_spec(deployment))?;
    // Digests are already supplied by the backend; registry resolution is unnecessary.
    docker(
        &[
            "stack",
            "deploy",
            "--with-registry-auth",
            "--compose-file",
            "-",
            "--resolve-image",
            "never",
            &stack,
        ],
        Some(&spec),
    )
    .await?;

    loop {
        let output = docker(&["service", "inspect", &service_name], None).await?;
        let services: Vec<Value> =
            serde_json::from_slice(&output).context("parse service inspection")?;
        let service = services.first().context("Docker returned no service")?;
        let tasks = inspect_tasks(&service_name).await?;
        if converged(service, &tasks, deployment, Utc::now())? {
            return Ok(());
        }
        // The worker bounds the entire deployment, including Docker commands, to 300 seconds.
        time::sleep(Duration::from_secs(2)).await;
    }
}

async fn inspect_tasks(service_name: &str) -> Result<Vec<Value>> {
    for attempt in 0..3 {
        let output = docker(
            &["service", "ps", "--quiet", "--no-trunc", service_name],
            None,
        )
        .await?;
        let ids = std::str::from_utf8(&output).context("parse task IDs")?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["inspect", "--type", "task"];
        args.extend(&ids);
        let output = docker_output(&args, None).await?;
        if output.status.success() {
            return serde_json::from_slice(&output.stdout).context("parse task inspection");
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        // Swarm may prune historical tasks between listing and inspection. Discard the
        // partial result and retry only when every diagnostic names a requested task.
        let missing_tasks = !stderr.is_empty()
            && stderr.lines().all(|line| {
                line.strip_prefix("Error response from daemon: task ")
                    .and_then(|message| message.strip_suffix(" not found"))
                    .is_some_and(|id| ids.contains(&id))
            });
        ensure!(missing_tasks, "docker inspect failed: {stderr}");
        ensure!(
            attempt < 2,
            "docker inspect failed: tasks kept disappearing during 3 inspection attempts: {stderr}"
        );
    }
    unreachable!("the final inspection attempt returns a result or error")
}

pub async fn running(application_id: &str) -> Result<Vec<RunningDeployment>> {
    validate_application_id(application_id).context(ErrorCode::InvalidArgument)?;
    let service = format!("sl-{application_id}_app");
    // Listing gives a structured absence result; Docker CLI failure text is not a contract.
    let output = docker(
        &[
            "service",
            "ls",
            "--filter",
            &format!("name={service}"),
            "--format",
            "{{.Name}}",
        ],
        None,
    )
    .await
    .context(ErrorCode::DockerError)?;
    let names = std::str::from_utf8(&output).context(ErrorCode::DockerError)?;
    if !names.lines().any(|name| name == service) {
        return Err(anyhow::anyhow!("application service not found")
            .context(ErrorCode::ApplicationNotFound));
    }
    let tasks = inspect_tasks(&service)
        .await
        .context(ErrorCode::DockerError)?;
    running_deployments(&tasks).context(ErrorCode::DockerError)
}

fn running_deployments(tasks: &[Value]) -> Result<Vec<RunningDeployment>> {
    let mut deployments = Vec::new();
    for task in tasks {
        // Include tasks still running during start-first updates, even if scheduled to stop.
        if task.pointer("/Status/State").and_then(Value::as_str) != Some("running") {
            continue;
        }
        let container = task
            .pointer("/Spec/ContainerSpec")
            .context("task has no container specification")?;
        let deployment = RunningDeployment {
            deployment_id: container
                .pointer("/Labels/sl-runner.deployment-id")
                .and_then(Value::as_str)
                .context("running task has no deployment ID")?
                .parse()
                .context("invalid running deployment ID")?,
            image: container
                .get("Image")
                .and_then(Value::as_str)
                .context("running task has no image")?
                .to_owned(),
        };
        if !deployments.contains(&deployment) {
            deployments.push(deployment);
        }
    }
    Ok(deployments)
}

pub async fn remove(application_id: &str) -> Result<()> {
    validate_application_id(application_id).context(ErrorCode::InvalidArgument)?;
    let stack = format!("sl-{application_id}");
    docker(&["stack", "rm", &stack], None).await?;
    tracing::info!(%application_id, "application stack removal requested");
    Ok(())
}

async fn docker(args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let output = docker_output(args, input).await?;
    ensure!(
        output.status.success(),
        "docker {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

async fn docker_output(args: &[&str], input: Option<&[u8]>) -> Result<std::process::Output> {
    let mut child = Command::new("docker")
        .args(args)
        .env("DOCKER_HOST", "unix:///var/run/docker.sock")
        .env_remove("DOCKER_CONTEXT")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("start Docker CLI")?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().context("open Docker stdin")?;
        stdin
            .write_all(input)
            .await
            .context("write stack specification")?;
        // Dropping stdin sends EOF before waiting for Docker.
    }
    child
        .wait_with_output()
        .await
        .context("wait for Docker CLI")
}

fn requested_container(container: &Value, deployment: &Deployment) -> bool {
    // The deployment ID is unique; Docker may normalize the image's familiar name.
    container
        .get("Labels")
        .and_then(|labels| labels.get(DEPLOYMENT_LABEL))
        .and_then(Value::as_str)
        == Some(deployment.deployment_id.to_string().as_str())
}

fn converged(
    service: &Value,
    tasks: &[Value],
    deployment: &Deployment,
    now: DateTime<Utc>,
) -> Result<bool> {
    let update = service
        .pointer("/UpdateStatus/State")
        .and_then(Value::as_str);
    if let Some(
        state @ ("paused" | "rollback_started" | "rollback_paused" | "rollback_completed"),
    ) = update
    {
        bail!(
            "Deployment failed during startup (service rollout {state}): {}. Check runtime logs for more details.",
            service
                .pointer("/UpdateStatus/Message")
                .and_then(Value::as_str)
                .unwrap_or("deployment did not converge")
        );
    }
    let container = service
        .pointer("/Spec/TaskTemplate/ContainerSpec")
        .context("service has no container specification")?;
    // Swarm can briefly expose the previous specification after accepting an update.
    if !requested_container(container, deployment) {
        return Ok(false);
    }
    let matching: Vec<&Value> = tasks
        .iter()
        .filter(|task| {
            task.pointer("/Spec/ContainerSpec")
                .is_some_and(|container| requested_container(container, deployment))
        })
        .collect();
    // A replacement must not hide a task that already exited during startup.
    for task in &matching {
        if let Some(
            state @ ("rejected" | "failed" | "complete" | "shutdown" | "orphaned" | "remove"),
        ) = task.pointer("/Status/State").and_then(Value::as_str)
        {
            let exit = task
                .pointer("/Status/ContainerStatus/ExitCode")
                .and_then(Value::as_i64)
                .map(|code| format!(" (exit code {code})"))
                .unwrap_or_default();
            bail!(
                "deployment task {state}{exit}: {}. Check runtime logs for more details.",
                task.pointer("/Status/Err")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("container exited before startup completed")
            );
        }
    }
    let mut ready = 0;
    for task in matching {
        if task["DesiredState"] != "running"
            || task.pointer("/Status/State").and_then(Value::as_str) != Some("running")
        {
            continue;
        }
        // This timestamp belongs to this task's transition to running, not its creation.
        let timestamp = task
            .pointer("/Status/Timestamp")
            .and_then(Value::as_str)
            .context("running task has no state timestamp")?;
        let running_since = DateTime::parse_from_rfc3339(timestamp)
            .context("running task has an invalid state timestamp")?;
        if now.signed_duration_since(running_since).num_seconds() >= STARTUP_WINDOW_SECONDS {
            ready += 1;
        }
    }
    Ok(ready >= deployment.replicas.unwrap_or(1)
        && (update.is_none() || update == Some("completed")))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::Utc;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::{DEPLOYMENT_LABEL, converged, stack_spec};
    use crate::deployment::types::Deployment;

    #[test]
    fn mounts_a_volume_and_stops_the_old_task_first() {
        let mut deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let spec = stack_spec(&deployment);
        let deploy = &spec["services"]["app"]["deploy"];
        assert!(spec.get("volumes").is_none());
        assert!(deploy.get("placement").is_none());
        assert_eq!(deploy["update_config"]["order"], "start-first");

        deployment.volume_path = Some("/var/lib/postgresql/data".to_owned());
        let spec = stack_spec(&deployment);
        let deploy = &spec["services"]["app"]["deploy"];
        assert_eq!(
            spec["services"]["app"]["volumes"],
            json!([{ "type": "volume", "source": "data", "target": "/var/lib/postgresql/data" }])
        );
        assert_eq!(spec["volumes"], json!({ "data": {} }));
        assert_eq!(deploy["update_config"]["order"], "stop-first");
        assert_eq!(deploy["rollback_config"]["order"], "stop-first");
        assert_eq!(
            deploy["placement"],
            json!({ "constraints": ["node.role == manager"] })
        );
    }

    #[test]
    fn runs_the_requested_replicas_without_a_volume() {
        let mut deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let spec = stack_spec(&deployment);
        assert_eq!(spec["services"]["app"]["deploy"]["replicas"], 1);

        deployment.replicas = Some(3);
        assert!(deployment.validate().is_ok());
        let spec = stack_spec(&deployment);
        assert_eq!(spec["services"]["app"]["deploy"]["replicas"], 3);

        deployment.volume_path = Some("/data".to_owned());
        assert!(deployment.validate().is_err());
        deployment.replicas = Some(1);
        assert!(deployment.validate().is_ok());
        deployment.replicas = Some(0);
        assert!(deployment.validate().is_err());
    }

    #[test]
    fn limits_memory_when_requested() {
        let mut deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let spec = stack_spec(&deployment);
        assert!(spec["services"]["app"]["deploy"].get("resources").is_none());

        deployment.memory_mb = Some(512);
        assert!(deployment.validate().is_ok());
        let spec = stack_spec(&deployment);
        assert_eq!(
            spec["services"]["app"]["deploy"]["resources"],
            json!({ "limits": { "memory": "512M" } })
        );

        deployment.memory_mb = Some(0);
        assert!(deployment.validate().is_err());
    }

    #[test]
    fn registers_an_internal_address_for_a_named_service() {
        let mut deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let spec = stack_spec(&deployment);
        assert_eq!(spec["services"]["app"]["networks"], json!(["sl-proxy"]));

        deployment.service_name = Some("postgres".to_owned());
        assert!(deployment.validate().is_ok());
        let spec = stack_spec(&deployment);
        assert_eq!(
            spec["services"]["app"]["networks"],
            json!({ "sl-proxy": { "aliases": ["postgres.internal"] } })
        );

        deployment.service_name = Some("bad name".to_owned());
        assert!(deployment.validate().is_err());
    }

    #[test]
    fn waits_for_swarm_to_apply_the_requested_deployment() {
        let deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let service = json!({
            "Spec": {
                "TaskTemplate": {
                    "ContainerSpec": {
                        "Image": deployment.image,
                        "Labels": { DEPLOYMENT_LABEL: Uuid::new_v4().to_string() }
                    }
                }
            }
        });

        assert!(!converged(&service, &[], &deployment, Utc::now()).unwrap());
    }

    #[test]
    fn accepts_docker_normalized_image_names() {
        let deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("docker.io/library/postgres@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let now = Utc::now();
        let container = json!({
            "Image": format!("postgres@sha256:{}", "a".repeat(64)),
            "Labels": { DEPLOYMENT_LABEL: deployment.deployment_id.to_string() }
        });
        let service = json!({ "Spec": { "TaskTemplate": { "ContainerSpec": container.clone() } } });
        let tasks: Vec<Value> = vec![json!({
            "DesiredState": "running",
            "Status": {
                "State": "running",
                "Timestamp": (now - chrono::Duration::seconds(10)).to_rfc3339()
            },
            "Spec": { "ContainerSpec": container }
        })];

        assert!(converged(&service, &tasks, &deployment, now).unwrap());
    }

    #[test]
    fn reports_a_running_requested_deployment_after_the_startup_window() {
        let mut deployment = Deployment {
            deployment_id: Uuid::new_v4(),
            application_id: "application".to_owned(),
            service_name: None,
            image: format!("registry/application@sha256:{}", "a".repeat(64)),
            env: BTreeMap::new(),
            volume_path: None,
            memory_mb: None,
            replicas: None,
        };
        let now = Utc::now();
        let container = json!({
            "Image": deployment.image,
            "Labels": { DEPLOYMENT_LABEL: deployment.deployment_id.to_string() }
        });
        let service = json!({ "Spec": { "TaskTemplate": { "ContainerSpec": container.clone() } } });
        let tasks: Vec<Value> = vec![json!({
            "DesiredState": "running",
            "Status": {
                "State": "running",
                "Timestamp": (now - chrono::Duration::seconds(10)).to_rfc3339()
            },
            "Spec": { "ContainerSpec": container }
        })];

        assert!(converged(&service, &tasks, &deployment, now).unwrap());

        deployment.replicas = Some(2);
        assert!(!converged(&service, &tasks, &deployment, now).unwrap());
        let tasks = [tasks.clone(), tasks].concat();
        assert!(converged(&service, &tasks, &deployment, now).unwrap());
    }
}
