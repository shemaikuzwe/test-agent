use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use super::{ApplicationCrashes, WINDOW, application_crashes};

fn now() -> DateTime<Utc> {
    "2026-12-28T12:00:00Z".parse().unwrap()
}

fn task(deployment_id: &str, slot: i64, state: &str, exit_code: i64, minutes_ago: i64) -> Value {
    let at = (now() - TimeDelta::minutes(minutes_ago)).to_rfc3339();
    json!({
        "Slot": slot,
        "CreatedAt": at,
        "Spec": { "ContainerSpec": { "Labels": {
            "sl-runner.application-id": "api",
            "sl-runner.deployment-id": deployment_id
        } } },
        "Status": {
            "State": state,
            "Timestamp": at,
            "ContainerStatus": { "ExitCode": exit_code }
        }
    })
}

fn api(tasks: &[Value]) -> ApplicationCrashes {
    let mut applications = application_crashes(tasks, now() - WINDOW).unwrap();
    assert_eq!(applications.len(), 1);
    applications.remove(0)
}

fn result(running: bool, crashes: usize, exit_code: Option<i64>) -> ApplicationCrashes {
    ApplicationCrashes {
        application_id: "api".to_owned(),
        running,
        crashes,
        exit_code,
    }
}

#[test]
fn counts_recent_crashes_and_reports_the_last_exit_code() {
    let tasks = [
        task("new", 1, "running", 0, 1),
        task("new", 1, "failed", 137, 2),
        task("new", 1, "failed", 1, 4),
        task("new", 1, "complete", 0, 9),
        task("new", 1, "failed", 1, 11),
    ];
    assert_eq!(api(&tasks), result(true, 3, Some(137)));
}

#[test]
fn ignores_copies_stopped_by_a_deployment_or_a_move() {
    let tasks = [
        task("new", 1, "running", 0, 1),
        task("new", 1, "shutdown", 137, 2),
        task("new", 1, "shutdown", 0, 3),
    ];
    assert_eq!(api(&tasks), result(true, 0, None));
}

#[test]
fn ignores_crashes_of_a_replaced_deployment() {
    let tasks = [
        task("new", 1, "running", 0, 1),
        task("old", 1, "failed", 1, 2),
        task("old", 1, "failed", 1, 3),
        task("old", 1, "failed", 1, 4),
    ];
    assert_eq!(api(&tasks), result(true, 0, None));
}

#[test]
fn a_node_restart_counts_once_for_every_copy() {
    let mut tasks = Vec::new();
    for slot in 1..=3 {
        tasks.push(task("new", slot, "running", 0, 1));
        tasks.push(task("new", slot, "failed", 0, 2));
    }
    assert_eq!(api(&tasks), result(true, 1, Some(0)));
}

#[test]
fn reports_a_copy_that_could_not_start() {
    let tasks = [task("new", 1, "rejected", 0, 1)];
    assert_eq!(api(&tasks), result(false, 1, None));
}

#[test]
fn skips_services_the_runner_did_not_deploy() {
    let mut proxy = task("new", 1, "failed", 1, 1);
    proxy["Spec"]["ContainerSpec"]["Labels"] = Value::Null;
    assert_eq!(application_crashes(&[proxy], now() - WINDOW).unwrap(), []);
}
