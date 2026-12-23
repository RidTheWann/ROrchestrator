//! Declarative schema shared with the Node app (`lib/db/schema.js`).

/// A database stamped lower gets a backup before its schema is changed. Must
/// equal the JS constant, or each app would back up after the other.
pub const SCHEMA_VERSION: i64 = 3;

pub const PRAGMA_SQL: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA temp_store = MEMORY;
PRAGMA mmap_size = 30000000;
PRAGMA cache_size = -64000;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
";

pub struct Table {
    pub name: &'static str,
    pub columns: &'static [(&'static str, &'static str)],
    pub primary_key: Option<&'static str>,
    pub indexes: &'static [&'static str],
}

impl Table {
    /// `buildCreateTableSql(name, def)`
    pub fn create_sql(&self) -> String {
        let mut cols: Vec<String> = self.columns.iter().map(|(k, v)| format!("{k} {v}")).collect();
        cols.extend(self.primary_key.map(String::from));
        format!("CREATE TABLE IF NOT EXISTS {} ({})", self.name, cols.join(", "))
    }
}

pub const TABLES: &[Table] = &[
    Table {
        name: "_meta",
        columns: &[
            ("key", "TEXT PRIMARY KEY"),
            ("value", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[],
    },
    Table {
        name: "settings",
        columns: &[
            ("id", "INTEGER PRIMARY KEY CHECK (id = 1)"),
            ("data", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[],
    },
    Table {
        name: "providerConnections",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("provider", "TEXT NOT NULL"),
            ("authType", "TEXT NOT NULL"),
            ("name", "TEXT"),
            ("email", "TEXT"),
            ("priority", "INTEGER"),
            ("isActive", "INTEGER DEFAULT 1"),
            ("data", "TEXT NOT NULL"),
            ("createdAt", "TEXT NOT NULL"),
            ("updatedAt", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_pc_provider ON providerConnections(provider)",
            "CREATE INDEX IF NOT EXISTS idx_pc_provider_active ON providerConnections(provider, isActive)",
            "CREATE INDEX IF NOT EXISTS idx_pc_priority ON providerConnections(provider, priority)",
        ],
    },
    Table {
        name: "providerNodes",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("type", "TEXT"),
            ("name", "TEXT"),
            ("data", "TEXT NOT NULL"),
            ("createdAt", "TEXT NOT NULL"),
            ("updatedAt", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_pn_type ON providerNodes(type)",
        ],
    },
    Table {
        name: "proxyPools",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("isActive", "INTEGER DEFAULT 1"),
            ("testStatus", "TEXT"),
            ("data", "TEXT NOT NULL"),
            ("createdAt", "TEXT NOT NULL"),
            ("updatedAt", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_pp_active ON proxyPools(isActive)",
            "CREATE INDEX IF NOT EXISTS idx_pp_status ON proxyPools(testStatus)",
        ],
    },
    Table {
        name: "apiKeys",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("key", "TEXT UNIQUE NOT NULL"),
            ("name", "TEXT"),
            ("machineId", "TEXT"),
            ("isActive", "INTEGER DEFAULT 1"),
            ("createdAt", "TEXT NOT NULL"),
            ("accessRestricted", "INTEGER DEFAULT 0"),
            ("accessAllow", "TEXT"),
            ("note", "TEXT"),
            ("limitType", "TEXT"),
            ("limitValue", "REAL"),
            ("limitReset", "TEXT"),
            ("expiresAt", "TEXT"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_ak_key ON apiKeys(key)",
        ],
    },
    Table {
        name: "combos",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("name", "TEXT UNIQUE NOT NULL"),
            ("kind", "TEXT"),
            ("models", "TEXT NOT NULL"),
            ("createdAt", "TEXT NOT NULL"),
            ("updatedAt", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_combo_name ON combos(name)",
        ],
    },
    Table {
        name: "kv",
        columns: &[
            ("scope", "TEXT NOT NULL"),
            ("key", "TEXT NOT NULL"),
            ("value", "TEXT NOT NULL"),
        ],
        primary_key: Some("PRIMARY KEY (scope, key)"),
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_kv_scope ON kv(scope)",
        ],
    },
    Table {
        name: "thinkingCache",
        columns: &[
            ("key", "TEXT PRIMARY KEY"),
            ("kind", "TEXT NOT NULL"),
            ("expiresAt", "INTEGER NOT NULL"),
            ("sizeBytes", "INTEGER NOT NULL"),
            ("payload", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_thinking_expiry ON thinkingCache(expiresAt, sizeBytes)",
        ],
    },
    Table {
        name: "usageHistory",
        columns: &[
            ("id", "INTEGER PRIMARY KEY AUTOINCREMENT"),
            ("timestamp", "TEXT NOT NULL"),
            ("provider", "TEXT"),
            ("model", "TEXT"),
            ("connectionId", "TEXT"),
            ("apiKey", "TEXT"),
            ("endpoint", "TEXT"),
            ("promptTokens", "INTEGER DEFAULT 0"),
            ("completionTokens", "INTEGER DEFAULT 0"),
            ("cost", "REAL DEFAULT 0"),
            ("status", "TEXT"),
            ("tokens", "TEXT"),
            ("meta", "TEXT"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_uh_ts ON usageHistory(timestamp DESC)",
            "CREATE INDEX IF NOT EXISTS idx_uh_provider ON usageHistory(provider)",
            "CREATE INDEX IF NOT EXISTS idx_uh_model ON usageHistory(model)",
            "CREATE INDEX IF NOT EXISTS idx_uh_conn ON usageHistory(connectionId)",
            "CREATE INDEX IF NOT EXISTS idx_uh_key_ts ON usageHistory(apiKey, timestamp)",
        ],
    },
    Table {
        name: "usageDaily",
        columns: &[
            ("dateKey", "TEXT PRIMARY KEY"),
            ("data", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[],
    },
    Table {
        name: "requestDetails",
        columns: &[
            ("id", "TEXT PRIMARY KEY"),
            ("timestamp", "TEXT NOT NULL"),
            ("provider", "TEXT"),
            ("model", "TEXT"),
            ("connectionId", "TEXT"),
            ("status", "TEXT"),
            ("data", "TEXT NOT NULL"),
        ],
        primary_key: None,
        indexes: &[
            "CREATE INDEX IF NOT EXISTS idx_rd_ts ON requestDetails(timestamp DESC)",
            "CREATE INDEX IF NOT EXISTS idx_rd_provider ON requestDetails(provider)",
            "CREATE INDEX IF NOT EXISTS idx_rd_model ON requestDetails(model)",
            "CREATE INDEX IF NOT EXISTS idx_rd_conn ON requestDetails(connectionId)",
        ],
    },
];
