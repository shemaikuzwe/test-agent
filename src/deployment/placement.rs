use std::{
    collections::{BTreeSet, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use tokio::time;

use crate::response::ErrorCode;

use super::{
    swarm::{MEMORY_LABEL, docker, inspect_tasks},
    types::Deployment,
};

const MIB: i64 = 1024 * 1024;
const SYSTEM_MEMORY: i64 = 128 * MIB;
const MOVE_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const DEDICATED_LABEL: &str = "sl-dedicated";
const START_FIRST: &str = "start-first";
const STOP_FIRST: &str = "stop-first";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Placement {
    pub update_order: &'static str,
    pub reserve_memory: bool,
}

#[derive(Debug, Default)]
pub struct Spread {
    pub moved: Vec<String>,
    pub failed: Vec<String>,
}

struct Node {
    id: String,
    hostname: String,
    manager: bool,
    dedicated: bool,
    memory: i64,
}

struct Task {
    node_id: String,
    application_id: String,
    memory: i64,
    has_volume: bool,
}

struct Copies<'a> {
    application_id: &'a str,
    has_volume: bool,
    node: Option<&'a str>,
    memory: i64,
    count: i64,
}

struct Cluster {
    nodes: Vec<Node>,
    tasks: Vec<Task>,
}

impl Cluster {
    async fn inspect() -> Result<Self> {
        let output = docker(&["node", "ls", "--quiet"], None).await?;
        let ids = std::str::from_utf8(&output).context("parse node IDs")?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        let mut args = vec!["node", "inspect"];
        args.extend(&ids);
        let nodes: Vec<Value> =
            serde_json::from_slice(&docker(&args, None).await?).context("parse node inspection")?;
        let mut args = vec!["node", "ps", "--filter", "desired-state=running"];
        args.extend(&ids);
        Self::parse(&nodes, &inspect_tasks(&args).await?)
    }

    fn parse(nodes: &[Value], tasks: &[Value]) -> Result<Self> {
        let nodes = nodes
            .iter()
            .filter(|node| {
                node.pointer("/Status/State").and_then(Value::as_str) == Some("ready")
                    && node.pointer("/Spec/Availability").and_then(Value::as_str) == Some("active")
            })
            .map(|node| {
                Ok(Node {
                    id: node["ID"].as_str().context("node has no ID")?.to_owned(),
                    hostname: node
                        .pointer("/Description/Hostname")
                        .and_then(Value::as_str)
                        .context("node has no hostname")?
                        .to_owned(),
                    manager: node.pointer("/Spec/Role").and_then(Value::as_str) == Some("manager"),
                    dedicated: node
                        .pointer("/Spec/Labels")
                        .and_then(|labels| labels.get(DEDICATED_LABEL)?.as_str())
                        == Some("true"),
                    memory: node
                        .pointer("/Description/Resources/MemoryBytes")
                        .and_then(Value::as_i64)
                        .context("node has no memory size")?,
                })
            })
            .collect::<Result<_>>()?;
        let mut listed = HashSet::new();
        let tasks = tasks
            .iter()
            .filter(|task| listed.insert(task["ID"].as_str()))
            .filter_map(|task| {
                let labels = task.pointer("/Spec/ContainerSpec/Labels")?;
                let memory = labels
                    .get(MEMORY_LABEL)
                    .and_then(|memory_mb| memory_mb.as_str()?.parse::<i64>().ok())
                    .map(|memory_mb| memory_mb * MIB)
                    .or_else(|| task.pointer("/Spec/Resources/Limits/MemoryBytes")?.as_i64())?;
                Some(Task {
                    node_id: task["NodeID"].as_str()?.to_owned(),
                    application_id: labels.get("sl-runner.application-id")?.as_str()?.to_owned(),
                    memory,
                    has_volume: task
                        .pointer("/Spec/ContainerSpec/Mounts")
                        .and_then(Value::as_array)
                        .is_some_and(|mounts| !mounts.is_empty()),
                })
            })
            .collect();
        Ok(Self { nodes, tasks })
    }

    fn shares_apps(&self) -> bool {
        self.nodes.iter().filter(|node| !node.dedicated).count() > 1
    }

    fn apps_without_volume(&self) -> BTreeSet<String> {
        self.tasks
            .iter()
            .filter(|task| !task.has_volume)
            .map(|task| task.application_id.clone())
            .collect()
    }

    fn update_order(&self, copies: &Copies) -> Result<&'static str> {
        if let Some(hostname) = copies.node {
            ensure!(
                self.nodes.iter().any(|node| node.hostname == hostname),
                "The dedicated node is not ready. Try again in a few minutes."
            );
        }
        let current: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|task| task.application_id == copies.application_id)
            .collect();
        let grows = current.iter().any(|task| task.memory < copies.memory);
        let alongside = if current.is_empty() || grows {
            copies.count
        } else {
            (copies.count - current.len() as i64).max(0) + 1
        };
        if !copies.has_volume && self.room(copies, false) >= alongside {
            return Ok(START_FIRST);
        }
        ensure!(
            self.room(copies, true) >= copies.count,
            "Not enough free memory on {} for {} x {}MB. Remove a service or a replica or add a node, then try again.",
            match copies.node {
                Some(_) => "the dedicated node",
                None if copies.has_volume => "the main node",
                None => "the project's nodes",
            },
            copies.count,
            copies.memory / MIB
        );
        Ok(STOP_FIRST)
    }

    fn room(&self, copies: &Copies, replaces_current: bool) -> i64 {
        self.nodes
            .iter()
            .filter(|node| match copies.node {
                Some(hostname) => node.hostname == hostname,
                None => !node.dedicated && (node.manager || !copies.has_volume),
            })
            .map(|node| {
                let used: i64 = self
                    .tasks
                    .iter()
                    .filter(|task| {
                        task.node_id == node.id
                            && !(replaces_current && task.application_id == copies.application_id)
                    })
                    .map(|task| task.memory)
                    .sum();
                (node.memory - SYSTEM_MEMORY - used).max(0) / copies.memory
            })
            .sum()
    }

    fn place(&self, deployment: &Deployment) -> Result<Placement> {
        let has_volume = deployment.volume_path.is_some();
        let update_order = match deployment.memory_mb {
            Some(memory_mb) if deployment.node.is_some() || self.shares_apps() => self
                .update_order(&Copies {
                    application_id: &deployment.application_id,
                    has_volume,
                    node: deployment.node.as_deref(),
                    memory: i64::from(memory_mb) * MIB,
                    count: i64::from(deployment.replicas.unwrap_or(1)),
                })?,
            _ if has_volume => STOP_FIRST,
            _ => START_FIRST,
        };
        Ok(Placement {
            update_order,
            reserve_memory: has_volume || self.shares_apps(),
        })
    }
}

pub(super) async fn place(deployment: &Deployment) -> Result<Placement> {
    Cluster::inspect().await?.place(deployment)
}

pub async fn spread() -> Result<Spread> {
    let cluster = Cluster::inspect().await.context(ErrorCode::DockerError)?;
    let mut spread = Spread::default();
    if !cluster.shares_apps() {
        return Ok(spread);
    }
    for application_id in cluster.apps_without_volume() {
        let result = time::timeout(MOVE_TIMEOUT, move_app(&application_id))
            .await
            .unwrap_or_else(|_| Err(anyhow!("move timed out")));
        match result {
            Ok(()) => {
                tracing::info!(%application_id, "application moved");
                spread.moved.push(application_id);
            }
            Err(error) => {
                tracing::warn!(%application_id, %error, "application could not be moved");
                spread.failed.push(application_id);
            }
        }
    }
    Ok(spread)
}

async fn move_app(application_id: &str) -> Result<()> {
    let cluster = Cluster::inspect().await?;
    let current: Vec<&Task> = cluster
        .tasks
        .iter()
        .filter(|task| task.application_id == application_id)
        .collect();
    let Some(task) = current.first() else {
        return Ok(());
    };
    let update_order = cluster.update_order(&Copies {
        application_id,
        has_volume: false,
        node: None,
        memory: task.memory,
        count: current.len() as i64,
    })?;
    docker(
        &[
            "service",
            "update",
            "--force",
            "--quiet",
            "--reserve-memory",
            &task.memory.to_string(),
            "--update-order",
            update_order,
            &format!("sl-{application_id}_app"),
        ],
        None,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
