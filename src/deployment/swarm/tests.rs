use std::collections::BTreeMap;

use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{DEPLOYMENT_LABEL, MEMORY_LABEL, converged, stack_spec};
use crate::deployment::{placement::Placement, types::Deployment};

const SINGLE_NODE: Placement = Placement {
    update_order: "start-first",
    reserve_memory: false,
};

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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
    };
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    let deploy = &spec["services"]["app"]["deploy"];
    assert!(spec.get("volumes").is_none());
    assert_eq!(
        deploy["placement"],
        json!({ "constraints": ["node.labels.sl-dedicated != true"] })
    );
    assert_eq!(deploy["update_config"]["order"], "start-first");

    deployment.volume_path = Some("/var/lib/postgresql/data".to_owned());
    let spec = stack_spec(
        &deployment,
        &Placement {
            update_order: "stop-first",
            reserve_memory: true,
        },
    );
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

    deployment.node = Some("sl-node-database".to_owned());
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert_eq!(
        spec["services"]["app"]["deploy"]["placement"],
        json!({ "constraints": ["node.hostname == sl-node-database"] })
    );
    deployment.volume_path = None;
    assert!(deployment.validate().is_err());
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
    };
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert_eq!(spec["services"]["app"]["deploy"]["replicas"], 1);

    deployment.replicas = Some(3);
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(&deployment, &SINGLE_NODE);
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
    };
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert!(spec["services"]["app"]["deploy"].get("resources").is_none());

    deployment.memory_mb = Some(512);
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert_eq!(
        spec["services"]["app"]["deploy"]["resources"],
        json!({ "limits": { "memory": "512M" } })
    );

    let spec = stack_spec(
        &deployment,
        &Placement {
            update_order: "start-first",
            reserve_memory: true,
        },
    );
    assert_eq!(
        spec["services"]["app"]["deploy"]["resources"],
        json!({ "limits": { "memory": "512M" }, "reservations": { "memory": "512M" } })
    );

    deployment.memory_mb = Some(0);
    assert!(deployment.validate().is_err());
}

#[test]
fn lets_a_container_use_more_memory_than_it_reserves() {
    let mut deployment: Deployment = serde_json::from_value(json!({
        "deploymentId": Uuid::new_v4(),
        "applicationId": "application",
        "image": format!("registry/application@sha256:{}", "a".repeat(64)),
        "env": {},
        "memoryMb": 512,
        "memoryLimitMb": 2048
    }))
    .unwrap();
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(
        &deployment,
        &Placement {
            update_order: "start-first",
            reserve_memory: true,
        },
    );
    let app = &spec["services"]["app"];
    assert_eq!(
        app["deploy"]["resources"],
        json!({ "limits": { "memory": "2048M" }, "reservations": { "memory": "512M" } })
    );
    assert_eq!(app["labels"][MEMORY_LABEL], "512");

    deployment.memory_limit_mb = Some(511);
    assert!(deployment.validate().is_err());
    deployment.memory_limit_mb = Some(2048);
    deployment.memory_mb = None;
    assert!(deployment.validate().is_err());
}

#[test]
fn checks_the_health_path_when_requested() {
    let mut deployment = Deployment {
        deployment_id: Uuid::new_v4(),
        application_id: "application".to_owned(),
        service_name: None,
        image: format!("registry/application@sha256:{}", "a".repeat(64)),
        env: BTreeMap::from([("PORT".to_owned(), "3000".to_owned())]),
        volume_path: None,
        memory_mb: None,
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
    };
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert!(spec["services"]["app"].get("healthcheck").is_none());

    deployment.health_path = Some("/health?probe=$1".to_owned());
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    let test = &spec["services"]["app"]["healthcheck"]["test"];
    assert_eq!(test[4], "/health?probe=$$1");
    assert!(!test[3].as_str().unwrap().replace("$$", "").contains('$'));

    for path in ["", "health", "/health check", "/health\r\nHost: other"] {
        deployment.health_path = Some(path.to_owned());
        assert!(deployment.validate().is_err());
    }
    deployment.health_path = Some("/health".to_owned());
    deployment.env.clear();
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
    };
    let spec = stack_spec(&deployment, &SINGLE_NODE);
    assert_eq!(spec["services"]["app"]["networks"], json!(["sl-proxy"]));

    deployment.service_name = Some("postgres".to_owned());
    assert!(deployment.validate().is_ok());
    let spec = stack_spec(&deployment, &SINGLE_NODE);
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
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
        memory_limit_mb: None,
        replicas: None,
        health_path: None,
        node: None,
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

#[test]
fn reports_the_failed_container_before_the_rollback() {
    let deployment = Deployment {
        deployment_id: Uuid::new_v4(),
        application_id: "application".to_owned(),
        service_name: None,
        image: format!("registry/application@sha256:{}", "a".repeat(64)),
        env: BTreeMap::new(),
        volume_path: None,
        memory_mb: None,
        memory_limit_mb: None,
        replicas: None,
        health_path: Some("/health".to_owned()),
        node: None,
    };
    let container = json!({
        "Labels": { DEPLOYMENT_LABEL: deployment.deployment_id.to_string() }
    });
    let service = json!({
        "Spec": { "TaskTemplate": { "ContainerSpec": { "Labels": {} } } },
        "UpdateStatus": { "State": "rollback_started", "Message": "update rolled back" }
    });
    let tasks = ["shutdown", "complete"].map(|state| {
        json!({
            "DesiredState": "shutdown",
            "Status": { "State": state, "ContainerStatus": { "ExitCode": 0 } },
            "Spec": { "ContainerSpec": container }
        })
    });

    let error = converged(&service, &tasks, &deployment, Utc::now()).unwrap_err();
    assert!(error.to_string().contains("task complete"));
    assert!(error.to_string().contains("health check at /health"));

    let error = converged(&service, &[], &deployment, Utc::now()).unwrap_err();
    assert!(error.to_string().contains("update rolled back"));
}
