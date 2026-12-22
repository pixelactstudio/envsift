//! Variables the code of a project does not explain by itself: the ones a system, a platform or a
//! tool sets, and the ones a library reads on its own.

use crate::rules::rules;

/// Who sets a variable, with its exact names.
const NAMES: &[(&str, &[&str])] = &[
    (
        "the system",
        &[
            "APPDATA",
            "DISPLAY",
            "EDITOR",
            "HOME",
            "HOSTNAME",
            "LANG",
            "LC_ALL",
            "LOCALAPPDATA",
            "LOGNAME",
            "PATH",
            "PWD",
            "SHELL",
            "TEMP",
            "TERM",
            "TMP",
            "TMPDIR",
            "TZ",
            "USER",
            "USERPROFILE",
            "WAYLAND_DISPLAY",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "XDG_STATE_HOME",
        ],
    ),
    ("Node tools", &["NODE_ENV", "NODE_OPTIONS"]),
    ("Next.js", &["NEXT_PHASE", "NEXT_RUNTIME"]),
    ("npm", &["INIT_CWD"]),
    ("Python", &["VIRTUAL_ENV"]),
    (
        "test runners",
        &["JEST_WORKER_ID", "TEST_WORKER_INDEX", "VITEST"],
    ),
    (
        "AI agents",
        &[
            "CLAUDECODE",
            "CLAUDE_CODE_CONTAINER_ID",
            "CLAUDE_CODE_REMOTE",
            "CLAUDE_CODE_REMOTE_SESSION_ID",
            "CODEX_SANDBOX",
            "CODEX_SANDBOX_NETWORK_DISABLED",
        ],
    ),
    (
        "CI systems",
        &["BUILDKITE", "CI", "CIRCLECI", "GITLAB_CI", "JENKINS_URL"],
    ),
    (
        "GitHub Actions",
        &[
            "GITHUB_ACTION",
            "GITHUB_ACTIONS",
            "GITHUB_ACTION_PATH",
            "GITHUB_ACTION_REPOSITORY",
            "GITHUB_ACTOR",
            "GITHUB_ACTOR_ID",
            "GITHUB_API_URL",
            "GITHUB_BASE_REF",
            "GITHUB_ENV",
            "GITHUB_EVENT_NAME",
            "GITHUB_EVENT_PATH",
            "GITHUB_GRAPHQL_URL",
            "GITHUB_HEAD_REF",
            "GITHUB_JOB",
            "GITHUB_OUTPUT",
            "GITHUB_PATH",
            "GITHUB_REF",
            "GITHUB_REF_NAME",
            "GITHUB_REF_PROTECTED",
            "GITHUB_REF_TYPE",
            "GITHUB_REPOSITORY",
            "GITHUB_REPOSITORY_ID",
            "GITHUB_REPOSITORY_OWNER",
            "GITHUB_REPOSITORY_OWNER_ID",
            "GITHUB_RETENTION_DAYS",
            "GITHUB_RUN_ATTEMPT",
            "GITHUB_RUN_ID",
            "GITHUB_RUN_NUMBER",
            "GITHUB_SERVER_URL",
            "GITHUB_SHA",
            "GITHUB_STEP_SUMMARY",
            "GITHUB_TRIGGERING_ACTOR",
            "GITHUB_WORKFLOW",
            "GITHUB_WORKFLOW_REF",
            "GITHUB_WORKFLOW_SHA",
            "GITHUB_WORKSPACE",
        ],
    ),
    ("GitHub Codespaces", &["CODESPACES", "CODESPACE_NAME"]),
    (
        "Vercel",
        &[
            "NEXT_PUBLIC_VERCEL_BRANCH_URL",
            "NEXT_PUBLIC_VERCEL_ENV",
            "NEXT_PUBLIC_VERCEL_PROJECT_PRODUCTION_URL",
            "NEXT_PUBLIC_VERCEL_TARGET_ENV",
            "NEXT_PUBLIC_VERCEL_URL",
            "VERCEL",
            "VERCEL_AUTOMATION_BYPASS_SECRET",
            "VERCEL_BRANCH_URL",
            "VERCEL_DEPLOYMENT_ID",
            "VERCEL_ENV",
            "VERCEL_OIDC_TOKEN",
            "VERCEL_PROJECT_PRODUCTION_URL",
            "VERCEL_REGION",
            "VERCEL_TARGET_ENV",
            "VERCEL_URL",
        ],
    ),
    ("Netlify", &["DEPLOY_PRIME_URL", "NETLIFY", "NETLIFY_DEV"]),
    (
        "Railway",
        &[
            "RAILWAY_ENVIRONMENT",
            "RAILWAY_ENVIRONMENT_NAME",
            "RAILWAY_PRIVATE_DOMAIN",
            "RAILWAY_PUBLIC_DOMAIN",
            "RAILWAY_REPLICA_ID",
            "RAILWAY_SERVICE_NAME",
            "RAILWAY_STATIC_URL",
        ],
    ),
    (
        "Fly.io",
        &[
            "FLY_ALLOC_ID",
            "FLY_APP_NAME",
            "FLY_IMAGE_REF",
            "FLY_MACHINE_ID",
            "FLY_MACHINE_VERSION",
            "FLY_PRIVATE_IP",
            "FLY_PROCESS_GROUP",
            "FLY_PUBLIC_IP",
            "FLY_REGION",
            "FLY_VM_MEMORY_MB",
        ],
    ),
    (
        "Render",
        &[
            "RENDER",
            "RENDER_EXTERNAL_HOSTNAME",
            "RENDER_EXTERNAL_URL",
            "RENDER_GIT_BRANCH",
            "RENDER_GIT_COMMIT",
            "RENDER_INSTANCE_ID",
            "RENDER_SERVICE_ID",
            "RENDER_SERVICE_NAME",
        ],
    ),
    (
        "Heroku",
        &[
            "DYNO",
            "HEROKU_APP_NAME",
            "HEROKU_RELEASE_VERSION",
            "HEROKU_SLUG_COMMIT",
        ],
    ),
    ("AWS Lambda", &["AWS_EXECUTION_ENV", "LAMBDA_TASK_ROOT"]),
    (
        "Amazon ECS",
        &[
            "ECS_CONTAINER_METADATA_URI",
            "ECS_CONTAINER_METADATA_URI_V4",
        ],
    ),
    ("Cloud Run", &["K_CONFIGURATION", "K_REVISION", "K_SERVICE"]),
    ("Cargo", &["CARGO_MANIFEST_DIR", "OUT_DIR"]),
];

/// The same by the start of the name.
const PREFIXES: &[(&str, &str)] = &[
    ("Next.js", "__NEXT_"),
    ("npm", "npm_"),
    ("GitHub Actions", "RUNNER_"),
    ("Vercel", "VERCEL_GIT_"),
    ("Vercel", "NEXT_PUBLIC_VERCEL_GIT_"),
    ("Cloudflare Pages", "CF_PAGES"),
    ("Railway", "RAILWAY_GIT_"),
    ("Railway", "RAILWAY_TCP_"),
    ("AWS Lambda", "AWS_LAMBDA_"),
    ("Kubernetes", "KUBERNETES_"),
    ("Cargo", "CARGO_BIN_"),
    ("Cargo", "CARGO_CFG_"),
    ("Cargo", "CARGO_FEATURE_"),
    ("Cargo", "CARGO_PKG_"),
    ("napi-rs", "NAPI_RS_"),
];

/// Names that libraries and tools read by themselves, so that no code has to mention them.
const LIBRARY_NAMES: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "BLOB_READ_WRITE_TOKEN",
    "CLERK_SECRET_KEY",
    "CLOUDINARY_URL",
    "DEBUG",
    "DJANGO_SETTINGS_MODULE",
    "EDGE_CONFIG",
    "GEMINI_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "GROQ_API_KEY",
    "HF_TOKEN",
    "HOST",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "KV_REST_API_TOKEN",
    "KV_REST_API_URL",
    "MISTRAL_API_KEY",
    "NO_COLOR",
    "NO_PROXY",
    "OPENAI_API_KEY",
    "PORT",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "TRIGGER_SECRET_KEY",
    "UPLOADTHING_TOKEN",
    "UPSTASH_REDIS_REST_TOKEN",
    "UPSTASH_REDIS_REST_URL",
];

/// The same by the start of the name.
const LIBRARY_PREFIXES: &[&str] = &[
    "AUTH_",
    "AWS_",
    "AZURE_",
    "BETTER_AUTH_",
    "BUNDLE_",
    "COMPOSE_",
    "DD_",
    "DOCKER_",
    "FLASK_",
    "GUNICORN_",
    "INNGEST_",
    "LANGCHAIN_",
    "LANGFUSE_",
    "LANGSMITH_",
    "NEW_RELIC_",
    "NEXTAUTH_",
    "NEXT_PUBLIC_CLERK_",
    "NEXT_TELEMETRY_",
    "NODE_",
    "OTEL_",
    "PG",
    "POSTGRES_",
    "PRISMA_",
    "PYTHON",
    "RAILS_",
    "SENTRY_",
    "TURBO_",
    "UVICORN_",
    "WATCHPACK_",
];

/// Names that a package reads by itself: the package, the first major version that does, and the
/// names. `*` at the end stands for anything.
const PACKAGE_NAMES: &[(&str, u32, &[&str])] = &[
    ("@ai-sdk/cohere", 0, &["COHERE_API_KEY"]),
    ("@ai-sdk/deepseek", 0, &["DEEPSEEK_API_KEY"]),
    ("@ai-sdk/fireworks", 0, &["FIREWORKS_API_KEY"]),
    ("@ai-sdk/gateway", 0, &["AI_GATEWAY_API_KEY"]),
    ("@ai-sdk/perplexity", 0, &["PERPLEXITY_API_KEY"]),
    ("@ai-sdk/xai", 0, &["XAI_API_KEY"]),
    ("@openrouter/ai-sdk-provider", 0, &["OPENROUTER_API_KEY"]),
    ("@pinecone-database/pinecone", 0, &["PINECONE_API_KEY"]),
    ("@upstash/qstash", 0, &["QSTASH_*"]),
    // For a model that is only a text, such as "openai/gpt-5".
    ("ai", 5, &["AI_GATEWAY_API_KEY"]),
    ("logfire", 0, &["LOGFIRE_*"]),
    ("replicate", 0, &["REPLICATE_API_TOKEN"]),
    ("resend", 0, &["RESEND_API_KEY"]),
];

/// Who sets this variable, when that is not the project: `the system`, `Vercel`, `GitHub
/// Actions`. Such a variable is not missing when no env file has it.
pub fn set_by(name: &str) -> Option<&'static str> {
    let exact = NAMES.iter().find(|(_, names)| names.contains(&name));
    let by_start = || {
        let mut prefixes = PREFIXES.iter();
        prefixes.find(|(_, prefix)| name.starts_with(prefix))
    };
    exact
        .map(|(who, _)| *who)
        .or_else(|| by_start().map(|(who, _)| *who))
}

/// Whether a library or tool may read this variable without the project mentioning it. Such a
/// variable is not useless when no code has its name.
pub fn is_read_by_libraries(name: &str) -> bool {
    LIBRARY_NAMES.contains(&name)
        || LIBRARY_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Whether `package` is known to read this variable by itself. `version` is what the manifest asks
/// for. One without a number, such as `catalog:`, can be any.
pub fn is_read_by(package: &str, version: &str, name: &str) -> bool {
    let is_it = |known: &str| match known.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => name == known,
    };
    let number = version.trim_start_matches(|c: char| !c.is_ascii_digit());
    let major: Option<u32> = number.split('.').next().and_then(|it| it.parse().ok());
    PACKAGE_NAMES.iter().any(|(known, since, names)| {
        *known == package
            && major.is_none_or(|major| major >= *since)
            && names.iter().any(|known| is_it(known))
    })
}

/// Words that many packages and variables start with, so they connect none of them.
const COMMON_WORDS: &[&str] = &[
    "api", "app", "auth", "cache", "client", "code", "cookie", "data", "database", "date", "db",
    "email", "env", "file", "form", "http", "image", "log", "mail", "max", "node", "queue",
    "server", "session", "test", "url", "user", "web",
];

/// Whether the variable is called like `package`, as `STRIPE_API_KEY` is like `stripe` and
/// `OCI_CONFIG_FILE` like `oci-common`. Then the package may read it by itself, but nobody knows.
pub fn is_named_like(package: &str, name: &str) -> bool {
    let name = rules().public_prefix(name).map_or(name, |prefix| {
        name.strip_prefix(prefix.prefix.as_str()).unwrap_or(name)
    });
    let word = name.split('_').next().unwrap_or(name).to_ascii_lowercase();
    let package = package.trim_start_matches('@').to_ascii_lowercase();
    let (owner, own) = package.split_once('/').unwrap_or(("", package.as_str()));
    // `is-hotkey` says nothing about `IS_PREMIUM`.
    let is_telling = word.len() > 2 && !COMMON_WORDS.contains(&word.as_str());
    let starts = |text: &str| {
        let mut words = text.split(|c: char| !c.is_ascii_alphanumeric());
        words.next() == Some(word.as_str())
    };
    // `@lexical/code` is not about `CODE_LIMIT`, `@tryvital/vital-node` is about `VITAL_KEY`.
    let is_own = owner.is_empty() || owner.contains(&word);
    let is_same = word == owner || (owner.is_empty() && word == own);
    !word.is_empty()
        && owner != "types"
        && (is_same || (is_telling && (starts(owner) || (is_own && starts(own)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_who_sets_a_variable() {
        assert_eq!(set_by("HOME"), Some("the system"));
        assert_eq!(set_by("NODE_ENV"), Some("Node tools"));
        assert_eq!(set_by("GITHUB_SHA"), Some("GitHub Actions"));
        assert_eq!(set_by("VERCEL_GIT_COMMIT_SHA"), Some("Vercel"));
        assert_eq!(set_by("npm_package_version"), Some("npm"));
        assert_eq!(set_by("__NEXT_ROUTER_BASEPATH"), Some("Next.js"));
        assert_eq!(set_by("CODEX_SANDBOX"), Some("AI agents"));
        assert_eq!(set_by("CARGO_PKG_VERSION"), Some("Cargo"));
        assert_eq!(set_by("NAPI_RS_FORCE_WASI"), Some("napi-rs"));
    }

    #[test]
    fn names_of_your_own_settings_are_not_automatic() {
        for name in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "GITHUB_CLIENT_SECRET",
            "GITHUB_TOKEN",
            "VERCEL_PROJECT_ID",
            "VERCEL_TOKEN",
            "FLY_API_TOKEN",
            "RAILWAY_TOKEN",
            "PORT",
            "DATABASE_URL",
        ] {
            assert_eq!(set_by(name), None, "{name}");
        }
    }

    #[test]
    fn knows_what_a_package_reads() {
        let gateway = "AI_GATEWAY_API_KEY";
        for version in ["^7.0.107", "5.0.0", "catalog:", "latest"] {
            assert!(is_read_by("ai", version, gateway), "{version}");
        }
        assert!(!is_read_by("ai", "^4.3.1", gateway));
        assert!(!is_read_by("ai", "^7.0.0", "AI_MODEL"));
        assert!(is_read_by("logfire", ">=4", "LOGFIRE_CONSOLE"));
    }

    #[test]
    fn a_name_can_belong_to_a_package() {
        assert!(is_named_like("stripe", "STRIPE_ORG_PRODUCT_ID"));
        assert!(is_named_like("@stripe/stripe-js", "NEXT_PUBLIC_STRIPE_KEY"));
        assert!(is_named_like("oci-common", "OCI_CONFIG_FILE"));
        assert!(is_named_like("ai", "AI_MODEL"));
        assert!(is_named_like("@daily-co/daily-js", "DAILY_SECRET"));
        assert!(is_named_like("@tryvital/vital-node", "VITAL_KEY"));
        assert!(!is_named_like("@lexical/code-core", "CODE_LIMIT"));
        assert!(!is_named_like("@react-email/render", "RENDER_URL"));
        assert!(!is_named_like("email-validator", "EMAIL_FROM_OLD"));
        assert!(!is_named_like("is-hotkey", "NEXT_PUBLIC_IS_PREMIUM"));
        assert!(!is_named_like("next", "NEXT_PUBLIC_STRIPE_KEY"));
        assert!(!is_named_like("stripe", "ORG_CREDITS"));
    }

    #[test]
    fn knows_what_libraries_read() {
        assert!(is_read_by_libraries("NEXTAUTH_SECRET"));
        assert!(is_read_by_libraries("AWS_REGION"));
        assert!(is_read_by_libraries("PGPASSWORD"));
        assert!(!is_read_by_libraries("STRIPE_SECRET_KEY"));
        assert!(!is_read_by_libraries("DATABASE_URL"));
    }
}
