use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use diesel::{prelude::*, sqlite::SqliteConnection};
use diesel_async::{
    AsyncConnection, AsyncMigrationHarness, RunQueryDsl,
    sync_connection_wrapper::SyncConnectionWrapper,
};
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
use uuid::Uuid;

use crate::deployment::types::{Deployment, JobState};

mod schema;

use self::schema::jobs;

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = jobs)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
struct JobRecord {
    deployment_id: String,
    state: String,
    image: String,
    error: Option<String>,
    updated_at: i64,
    created_at: i64,
    application_id: String,
    env: Option<String>,
    volume_path: Option<String>,
    service_name: Option<String>,
    memory_mb: Option<i32>,
    replicas: Option<i32>,
    health_path: Option<String>,
    memory_limit_mb: Option<i32>,
    node: Option<String>,
}

pub struct Job {
    pub deployment: Deployment,
    pub state: JobState,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl TryFrom<JobRecord> for Job {
    type Error = anyhow::Error;

    fn try_from(record: JobRecord) -> Result<Self> {
        Ok(Self {
            deployment: Deployment {
                deployment_id: record
                    .deployment_id
                    .parse()
                    .context("invalid stored deployment ID")?,
                application_id: record.application_id,
                image: record.image,
                env: record
                    .env
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .context("invalid stored environment")?
                    .unwrap_or_default(),
                volume_path: record.volume_path,
                service_name: record.service_name,
                memory_mb: record.memory_mb,
                memory_limit_mb: record.memory_limit_mb,
                replicas: record.replicas,
                health_path: record.health_path,
                node: record.node,
            },
            state: JobState::parse(&record.state)?,
            error: record.error,
            created_at: record.created_at,
            updated_at: record.updated_at,
        })
    }
}

pub struct Store {
    connection: SyncConnectionWrapper<SqliteConnection>,
}

impl Store {
    pub async fn open(directory: &Path) -> Result<Self> {
        let path = directory.join("runner.db");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .context("create runner database")?;
        let connection = SyncConnectionWrapper::<SqliteConnection>::establish(
            path.to_str().context("state path must be valid UTF-8")?,
        )
        .await
        .context("open runner database")?;
        let mut store = Self { connection };
        // `submit` and the daemon use separate processes: let them wait on each
        // other's writes instead of failing with SQLITE_BUSY.
        for pragma in ["PRAGMA busy_timeout = 5000", "PRAGMA journal_mode = WAL"] {
            diesel::sql_query(pragma)
                .execute(&mut store.connection)
                .await
                .context("configure runner database")?;
        }
        Ok(store)
    }

    pub async fn migrate(directory: &Path) -> Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .context("create runner state directory")?;
        let store = Self::open(directory).await?;
        let mut migrations = AsyncMigrationHarness::new(store.connection);
        migrations
            .run_pending_migrations(MIGRATIONS)
            .map_err(|error| anyhow::anyhow!("apply database migrations: {error}"))?;
        Ok(())
    }

    pub async fn enqueue_job(&mut self, deployment: &Deployment) -> Result<bool> {
        let now = now()?;
        let inserted = diesel::insert_or_ignore_into(jobs::table)
            .values((
                jobs::deployment_id.eq(deployment.deployment_id.to_string()),
                jobs::image.eq(&deployment.image),
                jobs::application_id.eq(deployment.application_id.to_string()),
                jobs::env.eq(serde_json::to_string(&deployment.env)?),
                jobs::volume_path.eq(&deployment.volume_path),
                jobs::service_name.eq(&deployment.service_name),
                jobs::memory_mb.eq(deployment.memory_mb),
                jobs::memory_limit_mb.eq(deployment.memory_limit_mb),
                jobs::replicas.eq(deployment.replicas),
                jobs::health_path.eq(&deployment.health_path),
                jobs::node.eq(&deployment.node),
                jobs::state.eq(JobState::Pending.as_str()),
                jobs::updated_at.eq(now),
                jobs::created_at.eq(now),
            ))
            .execute(&mut self.connection)
            .await?;
        Ok(inserted == 1)
    }

    pub async fn claim_next_job(&mut self) -> Result<Option<Job>> {
        let next = jobs::table
            .filter(jobs::state.eq(JobState::Pending.as_str()))
            .order((jobs::created_at.asc(), jobs::deployment_id.asc()))
            .select(JobRecord::as_select())
            .first(&mut self.connection)
            .await
            .optional()?;
        let Some(job) = next else {
            return Ok(None);
        };
        let claimed = diesel::update(
            jobs::table
                .find(&job.deployment_id)
                .filter(jobs::state.eq(JobState::Pending.as_str())),
        )
        .set((
            jobs::state.eq(JobState::Running.as_str()),
            jobs::updated_at.eq(now()?),
        ))
        .execute(&mut self.connection)
        .await?;
        if claimed == 0 {
            return Ok(None);
        }
        self.get_job(
            job.deployment_id
                .parse()
                .context("invalid stored deployment ID")?,
        )
        .await
        .map(Some)
    }

    pub async fn requeue_interrupted_job(&mut self) -> Result<usize> {
        Ok(
            diesel::update(jobs::table.filter(jobs::state.eq(JobState::Running.as_str())))
                .set((
                    jobs::state.eq(JobState::Pending.as_str()),
                    jobs::updated_at.eq(now()?),
                ))
                .execute(&mut self.connection)
                .await?,
        )
    }

    pub async fn get_job(&mut self, id: Uuid) -> Result<Job> {
        jobs::table
            .find(id.to_string())
            .select(JobRecord::as_select())
            .first(&mut self.connection)
            .await
            .context("read deployment state")
            .context(crate::response::ErrorCode::DatabaseError)?
            .try_into()
            .context(crate::response::ErrorCode::DatabaseError)
    }

    pub async fn complete_job(
        &mut self,
        id: Uuid,
        state: JobState,
        error: Option<&str>,
    ) -> Result<()> {
        ensure!(
            matches!(state, JobState::Deployed | JobState::Failed),
            "completion requires a terminal job state"
        );
        diesel::update(jobs::table.find(id.to_string()))
            .set((
                jobs::state.eq(state.as_str()),
                jobs::error.eq(error),
                jobs::updated_at.eq(now()?),
            ))
            .execute(&mut self.connection)
            .await?;
        Ok(())
    }
}

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}
