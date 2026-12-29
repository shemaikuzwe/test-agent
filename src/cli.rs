use clap::{Parser, Subcommand};
use uuid::Uuid;

#[derive(Parser)]
#[command(version, about = "Scriptylabs hosting deployment runner")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Remove the runner service and binary.
    Uninstall {
        /// Also delete saved state, registry credentials, and the runner account.
        #[arg(long)]
        purge: bool,
    },
    /// Check whether the installed runner service is active.
    Health,
    Upgrade {
        #[arg(long)]
        version: Option<String>,
    },
    Migrate,
    Submit {
        #[arg(long)]
        deployment_id: Uuid,
        #[arg(long)]
        image: String,
        #[arg(long)]
        application_id: String,
        /// Reachable as `<service-name>.internal` by other applications.
        #[arg(long)]
        service_name: Option<String>,
        /// Read a JSON object of environment string values from stdin.
        #[arg(long)]
        env_stdin: bool,
        #[arg(long)]
        volume_path: Option<String>,
        /// Memory the application counts as when nodes are filled.
        #[arg(long)]
        memory_mb: Option<i32>,
        /// Memory a container can use before it restarts. Defaults to `--memory-mb`.
        #[arg(long, requires = "memory_mb")]
        memory_limit_mb: Option<i32>,
        #[arg(long)]
        replicas: Option<i32>,
        /// HTTP path that must answer on the `PORT` environment variable.
        #[arg(long)]
        health_path: Option<String>,
        /// Dedicated node that holds the volume, instead of the main node.
        #[arg(long, requires = "volume_path")]
        node: Option<String>,
    },
    Rollback {
        deployment_id: Uuid,
    },
    Wait {
        deployment_id: Uuid,
    },
    Status {
        deployment_id: Uuid,
    },
    Running {
        application_id: String,
    },
    Remove {
        application_id: String,
    },
    Routes {
        application_id: String,
        #[arg(long)]
        port: u16,
        /// Omit to remove the application's route.
        #[arg(long, value_delimiter = ',')]
        hostnames: Vec<String>,
    },
    /// Move applications without a volume onto the nodes with free memory.
    Spread,
    /// List every application with its crashes in the last 10 minutes.
    Crashes,
    Daemon,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_environment_is_opt_in_and_rejects_old_arguments() {
        let args = [
            "sl-runner",
            "submit",
            "--deployment-id",
            "00000000-0000-4000-8000-000000000001",
            "--application-id",
            "app",
            "--image",
            "registry/app:latest",
        ];
        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Command::Submit {
                env_stdin: false,
                ..
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(args.into_iter().chain(["--env-stdin"]))
                .unwrap()
                .command,
            Command::Submit {
                env_stdin: true,
                ..
            }
        ));
        for argument in ["--env", "--hostname", "--port"] {
            assert!(Cli::try_parse_from(args.into_iter().chain([argument, "value"])).is_err());
        }
    }

    #[test]
    fn routes_accepts_a_comma_separated_hostname_list() {
        let cli = Cli::try_parse_from([
            "sl-runner",
            "routes",
            "app",
            "--port",
            "3000",
            "--hostnames",
            "one.example,two.example",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Routes { application_id, port: 3000, hostnames }
                if application_id == "app" && hostnames == ["one.example", "two.example"]
        ));
    }

    #[test]
    fn routes_accepts_no_hostnames() {
        let cli = Cli::try_parse_from(["sl-runner", "routes", "app", "--port", "3000"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Routes { hostnames, .. } if hostnames.is_empty()
        ));
    }
}
