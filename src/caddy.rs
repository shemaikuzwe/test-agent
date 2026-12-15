use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Method, StatusCode};
use serde::Serialize;

use crate::deployment::types::{validate_application_id, validate_hostname};

/// Published on the host only; `caddy.json` lists it in the admin origins.
const ADMIN_URL: &str = "http://127.0.0.1:2019";

#[derive(Debug, PartialEq, Serialize)]
pub struct Route {
    #[serde(rename = "@id")]
    id: String,
    #[serde(rename = "match")]
    matchers: [HostMatcher; 1],
    handle: [ReverseProxy; 1],
    terminal: bool,
}

#[derive(Debug, PartialEq, Serialize)]
struct HostMatcher {
    host: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
struct ReverseProxy {
    handler: &'static str,
    upstreams: [Upstream; 1],
}

#[derive(Debug, PartialEq, Serialize)]
struct Upstream {
    dial: String,
}

impl Route {
    /// Sends the application's hostnames to its Swarm service on the `sl-proxy` network.
    pub fn new(application_id: &str, port: u16, hostnames: Vec<String>) -> Result<Self> {
        validate_application_id(application_id)?;
        ensure!(port != 0, "port must be between 1 and 65535");
        for hostname in &hostnames {
            validate_hostname(hostname)?;
        }
        Ok(Self {
            id: route_id(application_id),
            matchers: [HostMatcher { host: hostnames }],
            handle: [ReverseProxy {
                handler: "reverse_proxy",
                upstreams: [Upstream {
                    dial: format!("sl-{application_id}_app:{port}"),
                }],
            }],
            terminal: true,
        })
    }
}

fn route_id(application_id: &str) -> String {
    format!("sl_{application_id}")
}

pub struct CaddyClient {
    http: reqwest::Client,
}

impl CaddyClient {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .context("create Caddy admin client")?;
        Ok(Self { http })
    }

    /// Replaces the application's route, or adds it when Caddy has none yet.
    pub async fn upsert_route(&self, route: &Route) -> Result<()> {
        let path = format!("/id/{}", route.id);
        if self.send(Method::PATCH, &path, Some(route)).await? == StatusCode::NOT_FOUND {
            let status = self
                .send(Method::POST, "/id/sl_routes/routes", Some(route))
                .await?;
            ensure!(status.is_success(), "Caddy admin returned HTTP {status}");
        }
        Ok(())
    }

    /// A route that is already gone counts as removed.
    pub async fn delete_route(&self, application_id: &str) -> Result<()> {
        validate_application_id(application_id)?;
        let path = format!("/id/{}", route_id(application_id));
        self.send(Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// Returns success and 404 statuses; any other answer is an error.
    async fn send(&self, method: Method, path: &str, route: Option<&Route>) -> Result<StatusCode> {
        let mut request = self
            .http
            .request(method, format!("{ADMIN_URL}{path}"))
            .header("Origin", ADMIN_URL);
        if let Some(route) = route {
            request = request.json(route);
        }
        let response = request.send().await.context("reach Caddy admin API")?;
        let status = response.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(status);
        }
        let body = response.text().await.unwrap_or_default();
        anyhow::bail!("Caddy admin returned HTTP {status}: {}", body.trim())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn serializes_a_reverse_proxy_route() {
        let route = Route::new(
            "app",
            3000,
            vec!["one.example.com".into(), "two.example.com".into()],
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(route).unwrap(),
            json!({
                "@id": "sl_app",
                "match": [{ "host": ["one.example.com", "two.example.com"] }],
                "handle": [{
                    "handler": "reverse_proxy",
                    "upstreams": [{ "dial": "sl-app_app:3000" }]
                }],
                "terminal": true
            })
        );
    }

    #[test]
    fn rejects_invalid_routing_input() {
        assert!(Route::new("app", 0, vec!["app.example.com".into()]).is_err());
        assert!(Route::new("app", 3000, vec!["https://app.example.com".into()]).is_err());
        assert!(Route::new("bad/app", 3000, vec!["app.example.com".into()]).is_err());
    }
}
