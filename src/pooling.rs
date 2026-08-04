// use async_trait::async_trait;
// use time::{OffsetDateTime, PrimitiveDateTime};

// #[async_trait]
// pub trait Store {
//     async fn get_connection_from_store(&self) -> <Self as DatabasePooling>::PooledConnection<'_> where Self: DatabasePooling {
//         self.get_connection().await
//     }
// }

// impl Store for SqlxAsync {}

#[tracing::instrument]
pub async fn get_connection<T: DatabasePooling + core::fmt::Debug>(
    pool: &T,
) -> T::PooledConnection<'_> {
    T::get_connection(pool).await
}

// pub async fn get_connection_from_store<T: DatabasePooling>(store: &Store<T>) -> T::PooledConnection<'_> {
//     store.master_pool
// }
use dotenvy::dotenv;

#[async_trait::async_trait]
pub trait DatabasePooling {
    type ConnectionManager;
    type ConnectionPool;
    type PooledConnection<'a>
    where
        Self: 'a;

    async fn build_pool(database_url: &str, max_size: u32) -> Self::ConnectionPool;
    async fn get_connection(&self) -> Self::PooledConnection<'_>;
}

#[cfg(feature = "diesel")]
#[derive(Clone, Debug)]
pub struct DieselAsync {
    pool: bb8::Pool<async_bb8_diesel::ConnectionManager<diesel::PgConnection>>,
}

#[cfg(feature = "diesel")]
impl DieselAsync {
    #[tracing::instrument]
    pub async fn new(database_url: &str) -> Self
    where
        Self: DatabasePooling,
    {
        dotenv().ok();
        let pool_size: u32 = std::env::var("DB_POOL_SIZE")
            .unwrap_or("10".to_string())
            .parse()
            .unwrap_or(10);
        let pool = Self::build_pool(database_url, pool_size).await;
        Self { pool }
    }
}

use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::AsyncPgConnection;

// diesel-async + deadpool — mirrors hyperswitch-card-vault's actual production setup
// (create_database_connection_pool in its src/storage.rs): only max_size is set,
// matching vault's shipped config (no recycle/create/wait timeouts configured there).
#[cfg(feature = "async_diesel")]
#[derive(Clone)]
pub struct DieselPureAsync {
    pool: diesel_async::pooled_connection::deadpool::Pool<AsyncPgConnection>,
}

// deadpool::managed::Pool<M>'s own Debug impl requires the pooled connection type
// (AsyncPgConnection) to be Debug, which it isn't — so derive can't be used here.
#[cfg(feature = "async_diesel")]
impl std::fmt::Debug for DieselPureAsync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DieselPureAsync").finish()
    }
}

#[cfg(feature = "async_diesel")]
impl DieselPureAsync {
    #[tracing::instrument]
    pub async fn new(database_url: &str) -> Self
    where
        Self: DatabasePooling,
    {
        dotenv().ok();
        let pool_size: u32 = std::env::var("DB_POOL_SIZE")
            .unwrap_or("10".to_string())
            .parse()
            .unwrap_or(10);
        let pool = Self::build_pool(database_url, pool_size).await;
        Self { pool }
    }
}

#[cfg(feature = "async_diesel")]
#[async_trait::async_trait]
impl DatabasePooling for DieselPureAsync {
    type ConnectionManager = AsyncDieselConnectionManager<AsyncPgConnection>;
    type ConnectionPool = diesel_async::pooled_connection::deadpool::Pool<AsyncPgConnection>;
    type PooledConnection<'a> = diesel_async::pooled_connection::deadpool::Object<AsyncPgConnection>;

    #[allow(clippy::expect_used)]
    async fn build_pool(database_url: &str, max_size: u32) -> Self::ConnectionPool {
        let manager = Self::ConnectionManager::new(database_url);
        diesel_async::pooled_connection::deadpool::Pool::builder(manager)
            .max_size(max_size as usize)
            .build()
            .expect("Failed to create PostgreSQL connection pool")
    }

    #[allow(clippy::expect_used)]
    #[tracing::instrument]
    async fn get_connection(&self) -> Self::PooledConnection<'_> {
        self.pool
            .get()
            .await
            .expect("Couldn't retrieve PostgreSQL connection")
    }
}

#[cfg(feature = "diesel")]
#[async_trait::async_trait]
impl DatabasePooling for DieselAsync {
    type ConnectionManager = async_bb8_diesel::ConnectionManager<diesel::PgConnection>;

    type ConnectionPool = bb8::Pool<Self::ConnectionManager>;

    type PooledConnection<'a> = bb8::PooledConnection<'a, Self::ConnectionManager>;

    #[allow(clippy::expect_used)]
    async fn build_pool(database_url: &str, max_size: u32) -> Self::ConnectionPool {
        let manager = Self::ConnectionManager::new(database_url);
        let max_lifetime_secs: u64 = std::env::var("DB_MAX_LIFETIME_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1800);
        let pool = Self::ConnectionPool::builder()
            .max_size(max_size)
            .queue_strategy(bb8::QueueStrategy::Fifo)
            .max_lifetime(Some(std::time::Duration::from_secs(max_lifetime_secs)));
        pool.build(manager)
            .await
            .expect("Failed to create PostgreSQL connection pool")
    }

    #[allow(clippy::expect_used)]
    #[tracing::instrument]
    async fn get_connection(&self) -> Self::PooledConnection<'_> {
        self.pool
            .get()
            .await
            .expect("Couldn't retrieve PostgreSQL connection")
    }
}

#[cfg(feature = "sqlx")]
#[derive(Clone, Debug)]
pub struct SqlxAsync {
    pool: sqlx::Pool<sqlx::Postgres>,
}
#[cfg(feature = "sqlx")]
impl SqlxAsync {
    pub async fn new(database_url: &str) -> Self
    where
        Self: DatabasePooling,
    {
        dotenv().ok();
        let pool_size: u32 = std::env::var("DB_POOL_SIZE")
            .unwrap_or("10".to_string())
            .parse()
            .unwrap_or(10);
        let pool = Self::build_pool(database_url, pool_size).await;
        Self { pool }
    }
}

#[cfg(feature = "sqlx")]
#[async_trait::async_trait]
impl DatabasePooling for SqlxAsync {
    type ConnectionManager = sqlx::postgres::PgPoolOptions;
    type ConnectionPool = sqlx::Pool<sqlx::Postgres>;
    type PooledConnection<'a> = &'a sqlx::Pool<sqlx::Postgres>;

    #[allow(clippy::expect_used)]
    async fn build_pool(database_url: &str, max_size: u32) -> Self::ConnectionPool {
        Self::ConnectionManager::new()
            .max_connections(max_size)
            .connect(database_url)
            .await
            .expect("Failed to create PostgreSQL connection pool")
    }

    #[allow(clippy::expect_used)]
    async fn get_connection(&self) -> Self::PooledConnection<'_> {
        &self.pool
    }
}

// impl From<sqlx::Pool<sqlx::Postgres>> for SqlxAsync {
//     fn from(value: sqlx::Pool<sqlx::Postgres>) -> Self {
//         Self {
//             pool: value
//         }
//     }
// }
