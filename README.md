# sl-runner

A Rust runner for platform-managed Scriptylabs Nodes. One project owns a Node;one persistent systemd daemon processes the local deployment queue. Hosting Service invokes `submit` to enqueue work with all
required deployment details.

## Build prerequisites

Diesel requires the system SQLite development library. On Ubuntu/Debian, install
it before building or running with Cargo:

```sh
sudo apt install libsqlite3-dev
```

If linking fails with `unable to find library -lsqlite3`, install this package
and retry the Cargo command.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

## Installation

Docker Engine, its CLI, `jq` and `libsqlite3-0` must already be installed on the
Ubuntu 24.04 or newer VM. The installer does not install any packages.

Install the published release with:

```sh
curl -fsSL https://github.com/shemaikuzwe/test-agent/releases/latest/download/install.sh | sudo bash -s -- \
  --registry 10.43.251.159 \
  --loki-url http://192.168.1.78:3100/loki/api/v1/push
```

The current installer configures an HTTP registry and HTTP application routing.
Log in as the runner afterward to pull private Harbor images (see below).


For the local development runner 

```sh
sudo bash scripts/install.sh --registry 10.43.251.159
```

To also install runtime log collection, pass the central Loki push endpoint:

```sh
sudo bash scripts/install.sh --registry 10.43.251.159 \
  --loki-url http://192.168.1.78:3100/loki/api/v1/push
```

The daemon starts at boot and restarts on failure. It checks the local queue
and processes jobs sequentially. On shutdown, it lets the current job finish;
after a restart, it requeues interrupted jobs.

From an Incus client with access to the VM, enqueue a deployment:

```sh
incus exec <vm-name> -- sudo -u sl-runner sl-runner submit \
  --deployment-id 00000000-0000-4000-8000-000000000002 \
  --application-id 00000000-0000-4000-8000-000000000003 \
  --image registry.example.com/project/app@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
```

```sh
systemctl status sl-runner.service
journalctl -u sl-runner.service -f
```

Upgrade to the latest published release, or select a specific version:

```sh
sudo sl-runner upgrade
sudo sl-runner upgrade --version v0.2.0
```

Check whether the installed runner daemon is running (no root required):

```sh
sl-runner health
```

Remove the runner service and binary:

```sh
sudo sl-runner uninstall
```

The database, registry credentials, and runner account are preserved for
reinstallation. To also permanently delete those:

```sh
sudo sl-runner uninstall --purge
```

Both commands stop and disable the daemon, remove its systemd unit and installed
binary, and remove the CLI symlink if it points to that binary. Docker, Swarm,
Caddy, and deployed applications remain running. Purging deletes
`/var/lib/sl-runner`, `/etc/sl-runner`, and the `sl-runner` user and group.

## Swarm execution

Install Docker Engine and its CLI in the project-owned VM before starting the
runner. Initialize an independent single-node Swarm during node provisioning:

```sh
sudo docker swarm init --advertise-addr <vm-ip>
```
## HTTP application routing

The installer deploys one official Caddy service per VM, publishing only port 80.
It creates the external `sl-proxy` overlay network shared by the proxy and routed
apps. The `routes` command configures Caddy through its admin API on `127.0.0.1:2019` (blocked from other hosts by the installer); Caddy
persists these changes across restarts. Proxy configuration is in `caddy-stack.yaml`
and `caddy.json`.

Submit the application, then set its hostnames and internal listening port:

```sh
sudo -u sl-runner sl-runner submit \
  --deployment-id "$(cat /proc/sys/kernel/random/uuid)" \
  --application-id 00000000-0000-4000-8000-000000000002 \
  --image 10.43.251.159/library/me@sha256:7af09b9e96856e36399145a6205f4cf6e42c05e8c2bfdd2404d40fa114075eee

sudo -u sl-runner sl-runner routes 00000000-0000-4000-8000-000000000002 \
  --port 3000 --hostnames sl.local
```

The port is the application's internal listening port, not a published VM port.
The app must listen on all container interfaces. A comma-separated hostname list
routes every listed hostname to the application. Omit `--hostnames` to remove the
route and keep the application private. Removing an application also removes its
route.

`scripts/test-submit.sh` uses `sl.local` and port 3000 with a fixed application ID. Copy it to the VM and run it as root after upgrading.

For browser testing, add this entry to your PC's `/etc/hosts`:

```text
10.43.251.5 sl.local
```

Then open `http://sl.local`. A DNS-independent check from your PC is:

```sh
curl --noproxy '*' --resolve sl.local:80:10.43.251.5 http://sl.local
```

## Private registry authentication

Log in on the SL-NODE as the runner, using a Harbor project robot account with only
Pull Repository permission:

```sh
sudo -u sl-runner docker --config /etc/sl-runner/docker login 10.43.251.159
```

## Application environment variables

Pass a JSON object of string values through stdin using `--env-stdin`:

```sh
sl-runner submit ... --env-stdin < environment.json
```

For example, `environment.json` can contain:

```json
{"NODE_ENV":"production","TOKEN":"value=with$dollars","EMPTY":""}
```


## Internal address

Pass `--service-name` to let other applications on the `sl-proxy` network reach the
application by name:

```sh
sl-runner submit ... --service-name postgres
```

The application is then available at `postgres.internal` on its listening port. The
address does not depend on the node running it.

## Persistent volume

Pass `--volume-path` to keep one container directory across deployments:

```sh
sl-runner submit ... --volume-path /var/lib/postgresql/data
```

The data lives in the Docker volume `sl-<application-id>_data`. Updates use `stop-first`
so two containers never write to it together, which causes brief downtime. Rollback
restores the image, not the data, and `remove` keeps the volume.

## Memory

Pass `--memory-mb` to set the memory an application counts as when nodes are filled. The
container restarts when it goes over. Without it, memory is unlimited:

```sh
sl-runner submit ... --memory-mb 512
```

Pass `--memory-limit-mb` as well to let the container use more while the node has free
memory. This one still counts as 512 MB and restarts above 2 GB:

```sh
sl-runner submit ... --memory-mb 512 --memory-limit-mb 2048
```

## Replicas

Pass `--replicas` to run several copies of an application. Without it, one copy runs:

```sh
sl-runner submit ... --replicas 3
```

The deployment succeeds once every copy is running, and `--memory-mb` applies to each one.
Applications with a volume always run one copy, on the Swarm manager that holds their data.

## Health check

Pass `--health-path` to check an application over HTTP, on the port in its `PORT`
environment variable. Without it, no check is added:

```sh
sl-runner submit ... --env-stdin --health-path /health <<< '{"PORT":"3000"}'
```

Any 2xx or 3xx answer is healthy. A new copy gets traffic once it is healthy, and a deployment
whose copies never become healthy fails. A copy that later fails three checks in a row is
replaced. The first 60 seconds are for starting up and failures in them do not count.

The check runs inside the container and needs `bash` in the image.

## Several nodes

After another node joins the Swarm, move the running applications onto the nodes with
free memory:

```sh
sl-runner spread
```

Applications with a volume stay on the manager. With more than one node, every deployment
reserves its memory. A new copy starts before the old one stops when a node has room for it;
otherwise the old copy stops first. A deployment that fits on no node fails and leaves the
running copies alone.

The log collector reserves 128 MB on every node, so applications never take the memory the
system needs. Set it once on nodes installed before this version:

```sh
sudo docker service update --reserve-memory 128M sl-logs_alloy
```

## Crashes

List every application with its crashes in the last 10 minutes. Run it on the main node; it
covers the applications on all nodes:

```sh
sl-runner crashes
```

`crashes` is the count of the copy that crashed most, and only covers the newest deployment.
Copies stopped by a deployment or a move are not crashes. `exitCode` belongs to the last
crash; `137` usually means the application ran out of memory.

## Rollback

Restore a successful deployment from this runner's local history:

```sh
sl-runner rollback --deployment-id <previous-successful-deployment-id>
```

### Publishing new version

```sh

git tag v0.1.0
git push origin v0.1.0

```

## Programmatic command responses

Commands write exactly one JSON result followed by a newline to stdout. Diagnostic
logs go to stderr and retain their tracing format. Parse stdout separately rather
than combining both streams. `daemon` writes its result when it exits; its startup
and operational messages are logs.

Every result has `timestamp` (UTC RFC 3339), `command`, `status`, and `data`.
`status` is `SUCCESS` or `ERROR` and describes the command outcome. Deployment
`state` is separately one of `pending`, `running`, `deployed`, or `failed`.
A successful `status` lookup can therefore return a failed deployment.

Exit codes are `0` for success, `1` for execution/output failures, and `2` for
invalid arguments. `--help` and `--version` remain text and exit successfully.
Argument errors use `command: null` when no recognized command was supplied and
`data: {}`. Their messages omit supplied values, which may contain secrets.

Example successful wait:

```json
{
  "timestamp": "2026-10-22T13:04:47.687650Z",
  "command": "wait",
  "status": "SUCCESS",
  "data": {
    "message": "deployment deployed",
    "deploymentId": "bdd03f0a-55e4-4c9e-96cc-4f47d458ee99",
    "state": "deployed"
  }
}
```

Errors add an `error` object with a stable `code` and informational `message`:

```json
{
  "timestamp": "2026-10-22T13:04:47.687650Z",
  "command": "wait",
  "status": "ERROR",
  "data": {
    "deploymentId": "bdd03f0a-55e4-4c9e-96cc-4f47d458ee99",
    "state": "failed",
    "message": "deployment failed"
  },
  "error": {
    "code": "DEPLOYMENT_FAILED",
    "message": "recorded deployment failure reason"
  }
}
```

| Error code | Meaning |
| --- | --- |
| `INVALID_ARGUMENT` | Invalid CLI arguments or deployment input |
| `DEPLOYMENT_NOT_FOUND` | Deployment ID is absent from local history |
| `DEPLOYMENT_FAILED` | `wait` observed a failed deployment |
| `INVALID_ROLLBACK_TARGET` | Target deployment was not successful |
| `APPLICATION_NOT_FOUND` | Application service is absent from Swarm |
| `DATABASE_ERROR` | State directory, SQLite, or migration operation failed |
| `DOCKER_ERROR` | Docker execution or inspection failed |
| `PROXY_ERROR` | Caddy admin route update failed |
| `INTERNAL_ERROR` | Unexpected runner failure |

## Docker storage cleanup

Installation and upgrades enable `sl-runner-cleanup.timer` in each VM. It runs
at 03:00 in the VM timezone and catches up after boot if a scheduled run was
missed. The oneshot service first prunes stopped containers, then unused images,
with a seven-day (`168h`) creation-age threshold. This is not time since last use.
Running containers and their images, volumes, and networks are preserved.
Removed rollback images must be pulled from Harbor again.

Inspect the schedule, cleanup output, and Docker disk usage:

```sh
systemctl list-timers sl-runner-cleanup.timer
journalctl -u sl-runner-cleanup.service
docker system df -v
```

Uninstalling the runner stops cleanup and removes both units.
