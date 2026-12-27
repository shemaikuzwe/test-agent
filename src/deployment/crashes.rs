use std::collections::BTreeMap;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use crate::response::ErrorCode;

use super::{
    swarm::{DEPLOYMENT_LABEL, docker, inspect_tasks},
    types::ApplicationCrashes,
};

const WINDOW: TimeDelta = TimeDelta::minutes(10);

struct Task<'a> {
    deployment_id: &'a str,
    slot: Option<i64>,
    state: &'a str,
    exit_code: Option<i64>,
    created_at: DateTime<Utc>,
    changed_at: DateTime<Utc>,
}

pub async fn crashes() -> Result<Vec<ApplicationCrashes>> {
    let output = docker(&["service", "ls", "--quiet"], None)
        .await
        .context(ErrorCode::DockerError)?;
    let ids = std::str::from_utf8(&output).context(ErrorCode::DockerError)?;
    if ids.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["service", "ps"];
    args.extend(ids.split_whitespace());
    let tasks = inspect_tasks(&args).await.context(ErrorCode::DockerError)?;
    application_crashes(&tasks, Utc::now() - WINDOW).context(ErrorCode::DockerError)
}

fn application_crashes(tasks: &[Value], since: DateTime<Utc>) -> Result<Vec<ApplicationCrashes>> {
    let mut applications: BTreeMap<&str, Vec<Task>> = BTreeMap::new();
    for task in tasks {
        if let Some(application_id) = label(task, "sl-runner.application-id") {
            applications
                .entry(application_id)
                .or_default()
                .push(parse_task(task)?);
        }
    }
    Ok(applications
        .into_iter()
        .map(|(application_id, tasks)| summarize(application_id, &tasks, since))
        .collect())
}

fn summarize(application_id: &str, tasks: &[Task], since: DateTime<Utc>) -> ApplicationCrashes {
    let current = tasks
        .iter()
        .max_by_key(|task| task.created_at)
        .map(|task| task.deployment_id);
    let mut running = false;
    let mut crashes_per_copy: BTreeMap<Option<i64>, usize> = BTreeMap::new();
    let mut last_crash: Option<&Task> = None;
    for task in tasks {
        if Some(task.deployment_id) != current {
            continue;
        }
        running |= task.state == "running";
        if matches!(task.state, "failed" | "complete" | "rejected") && task.changed_at >= since {
            *crashes_per_copy.entry(task.slot).or_default() += 1;
            if last_crash.is_none_or(|last| task.changed_at > last.changed_at) {
                last_crash = Some(task);
            }
        }
    }
    ApplicationCrashes {
        application_id: application_id.to_owned(),
        running,
        crashes: crashes_per_copy.into_values().max().unwrap_or(0),
        exit_code: last_crash.and_then(|task| task.exit_code),
    }
}

fn parse_task(task: &Value) -> Result<Task<'_>> {
    let state = task
        .pointer("/Status/State")
        .and_then(Value::as_str)
        .context("task has no state")?;
    Ok(Task {
        deployment_id: label(task, DEPLOYMENT_LABEL).context("task has no deployment ID")?,
        slot: task["Slot"].as_i64(),
        state,
        exit_code: task
            .pointer("/Status/ContainerStatus/ExitCode")
            .and_then(Value::as_i64)
            .filter(|_| state != "rejected"),
        created_at: timestamp(task, "/CreatedAt")?,
        changed_at: timestamp(task, "/Status/Timestamp")?,
    })
}

fn label<'a>(task: &'a Value, name: &str) -> Option<&'a str> {
    task.pointer("/Spec/ContainerSpec/Labels")?
        .get(name)?
        .as_str()
}

fn timestamp(task: &Value, path: &str) -> Result<DateTime<Utc>> {
    let value = task
        .pointer(path)
        .and_then(Value::as_str)
        .with_context(|| format!("task has no {path}"))?;
    Ok(DateTime::parse_from_rfc3339(value)
        .with_context(|| format!("task has an invalid {path}"))?
        .to_utc())
}

#[cfg(test)]
mod tests;
