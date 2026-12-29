use serde_json::{Value, json};
use uuid::Uuid;

use super::{Cluster, Copies, MIB, Placement, START_FIRST, STOP_FIRST, SYSTEM_MEMORY};
use crate::deployment::types::Deployment;

fn node(id: &str, role: &str, memory_mb: i64) -> Value {
    json!({
        "ID": id,
        "Spec": { "Role": role, "Availability": "active" },
        "Status": { "State": "ready" },
        "Description": {
            "Hostname": id,
            "Resources": { "MemoryBytes": memory_mb * MIB + SYSTEM_MEMORY }
        }
    })
}

fn task(node_id: &str, application_id: &str, memory_mb: i64) -> Value {
    json!({
        "ID": Uuid::new_v4(),
        "NodeID": node_id,
        "Spec": {
            "ContainerSpec": { "Labels": { "sl-runner.application-id": application_id } },
            "Resources": { "Limits": { "MemoryBytes": memory_mb * MIB } }
        }
    })
}

fn database(node_id: &str, application_id: &str, memory_mb: i64) -> Value {
    let mut task = task(node_id, application_id, memory_mb);
    task["Spec"]["ContainerSpec"]["Mounts"] = json!([{ "Type": "volume" }]);
    task
}

fn two_nodes(tasks: &[Value]) -> Cluster {
    Cluster::parse(
        &[node("main", "manager", 2048), node("app", "worker", 1024)],
        tasks,
    )
    .unwrap()
}

fn copies(memory_mb: i64, count: i64) -> Copies<'static> {
    Copies {
        application_id: "api",
        has_volume: false,
        node: None,
        memory: memory_mb * MIB,
        count,
    }
}

fn deployment(volume_path: Option<&str>) -> Deployment {
    serde_json::from_value(json!({
        "deploymentId": "00000000-0000-4000-8000-000000000002",
        "applicationId": "api",
        "image": format!("registry/api@sha256:{}", "a".repeat(64)),
        "env": {},
        "volumePath": volume_path,
        "memoryMb": 512
    }))
    .unwrap()
}

#[test]
fn starts_the_new_copy_first_when_a_node_has_room() {
    let cluster = two_nodes(&[task("main", "api", 1024), task("main", "web", 1024)]);
    assert_eq!(cluster.update_order(&copies(1024, 1)).unwrap(), START_FIRST);
}

#[test]
fn counts_the_memory_of_an_app_instead_of_its_limit() {
    let mut web = task("main", "web", 2048);
    web["Spec"]["ContainerSpec"]["Labels"]["sl-runner.memory-mb"] = json!("512");
    let cluster = two_nodes(&[web, task("app", "old", 1024)]);
    assert_eq!(cluster.room(&copies(512, 1), false), 3);
}

#[test]
fn counts_a_task_listed_twice_once() {
    let web = task("main", "web", 1024);
    let cluster = two_nodes(&[web.clone(), web, task("app", "worker", 1024)]);
    assert_eq!(cluster.update_order(&copies(1024, 1)).unwrap(), START_FIRST);
}

#[test]
fn stops_the_old_copy_first_when_every_node_is_full() {
    let cluster = two_nodes(&[
        task("main", "api", 1024),
        task("main", "web", 1024),
        task("app", "worker", 1024),
    ]);
    assert_eq!(cluster.update_order(&copies(1024, 1)).unwrap(), STOP_FIRST);
}

#[test]
fn needs_room_for_every_copy_when_each_one_grows() {
    let tasks = [task("main", "api", 512), task("main", "api", 512)];
    let cluster = two_nodes(&tasks);
    assert_eq!(cluster.update_order(&copies(512, 2)).unwrap(), START_FIRST);
    assert_eq!(cluster.update_order(&copies(1024, 2)).unwrap(), START_FIRST);
    assert_eq!(cluster.update_order(&copies(1024, 3)).unwrap(), STOP_FIRST);
}

#[test]
fn refuses_a_copy_that_fits_on_no_single_node() {
    let cluster = two_nodes(&[task("main", "web", 1024), task("app", "worker", 512)]);
    let error = cluster.update_order(&copies(1536, 1)).unwrap_err();
    assert!(error.to_string().contains("1 x 1536MB"));
}

#[test]
fn keeps_volumes_on_the_main_node() {
    let mut request = copies(1024, 1);
    request.has_volume = true;
    let cluster = two_nodes(&[database("main", "api", 1024), task("main", "web", 1024)]);
    assert_eq!(cluster.update_order(&request).unwrap(), STOP_FIRST);

    let cluster = two_nodes(&[task("main", "web", 2048)]);
    let error = cluster.update_order(&request).unwrap_err();
    assert!(error.to_string().contains("the main node"));
}

#[test]
fn keeps_a_dedicated_node_for_its_own_database() {
    let mut dedicated = node("database", "worker", 4096);
    dedicated["Spec"]["Labels"] = json!({ "sl-dedicated": "true" });
    let cluster = Cluster::parse(
        &[node("main", "manager", 2048), dedicated],
        &[task("main", "web", 1024)],
    )
    .unwrap();
    assert!(!cluster.shares_apps());
    assert_eq!(cluster.room(&copies(1024, 1), false), 1);

    let mut request = copies(4096, 1);
    request.has_volume = true;
    assert_eq!(cluster.room(&request, false), 0);
    request.node = Some("database");
    assert_eq!(cluster.update_order(&request).unwrap(), STOP_FIRST);

    request.node = Some("missing");
    let error = cluster.update_order(&request).unwrap_err();
    assert!(error.to_string().contains("not ready"));
}

#[test]
fn ignores_nodes_that_are_down_or_being_removed() {
    let mut drained = node("app", "worker", 1024);
    drained["Spec"]["Availability"] = json!("drain");
    let mut down = node("lost", "worker", 1024);
    down["Status"]["State"] = json!("down");
    let cluster = Cluster::parse(&[node("main", "manager", 2048), drained, down], &[]).unwrap();
    assert_eq!(cluster.nodes.len(), 1);
}

#[test]
fn moves_only_apps_without_a_volume() {
    let cluster = two_nodes(&[
        task("main", "api", 512),
        task("app", "api", 512),
        database("main", "mysql", 512),
    ]);
    assert_eq!(
        Vec::from_iter(cluster.apps_without_volume()),
        ["api".to_owned()]
    );
}

#[test]
fn reserves_app_memory_only_with_more_than_one_node() {
    let single = Cluster::parse(
        &[node("main", "manager", 2048)],
        &[task("main", "web", 2048)],
    )
    .unwrap();
    assert_eq!(
        single.place(&deployment(None)).unwrap(),
        Placement {
            update_order: START_FIRST,
            reserve_memory: false
        }
    );
    assert_eq!(
        single.place(&deployment(Some("/data"))).unwrap(),
        Placement {
            update_order: STOP_FIRST,
            reserve_memory: true
        }
    );
    assert!(
        two_nodes(&[])
            .place(&deployment(None))
            .unwrap()
            .reserve_memory
    );
}
