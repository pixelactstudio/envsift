use super::*;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn workspace(files: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
    let dir = project(files);
    let workspace = Workspace::discover(dir.path()).unwrap();
    (dir, workspace)
}

fn loaded(workspace: &Workspace, app: &str) -> Vec<String> {
    let app = workspace.app(app).unwrap();
    app.env_files.iter().map(|file| file.path.clone()).collect()
}

fn dirs(workspace: &Workspace, is_app: bool) -> Vec<&str> {
    let apps = workspace.apps.iter().filter(|app| app.is_app == is_app);
    apps.map(|app| app.dir.as_str()).collect()
}

/// The parts of cal.com that decide which env files its apps load.
const MONOREPO: &[(&str, &str)] = &[
    ("turbo.json", "{}"),
    ("yarn.lock", ""),
    (
        "docker-compose.yml",
        "services:\n  app:\n    build:\n      context: .\n    env_file: .env\n",
    ),
    (
        "package.json",
        r#"{"name": "monorepo", "private": true, "workspaces": ["apps/*", "packages/*"],
            "scripts": {"dev": "turbo run dev", "start": "turbo run start"}}"#,
    ),
    (".env", "DATABASE_URL=postgres://localhost/app\nPORT=1\n"),
    (".env.example", "DATABASE_URL=\n"),
    (".env.appStore.example", "STRIPE_KEY=\n"),
    (
        "apps/web/package.json",
        r#"{"name": "@acme/web", "scripts": {"start": "next start"},
            "dependencies": {"next": "15", "@acme/ui": "*", "@acme/db": "*"},
            "devDependencies": {"dotenv": "16"}}"#,
    ),
    (
        "apps/web/next.config.ts",
        "import { config as dotenvConfig } from \"dotenv\";\n\n\
         dotenvConfig({ path: \"../../.env\" });\nexport default {};\n",
    ),
    ("apps/web/test/.env.test.example", "A=\n"),
    ("apps/web/test/docker-compose.yml", "services: {}\n"),
    (
        "apps/api/v2/package.json",
        r#"{"name": "@acme/api-v2", "scripts": {"start": "nest start"},
            "dependencies": {"@nestjs/core": "11", "dotenv": "16", "@acme/db": "*"}}"#,
    ),
    ("apps/api/v2/src/main.ts", "import \"dotenv/config\";\n"),
    (
        "apps/api/v2/src/app.module.ts",
        "ConfigModule.forRoot({ ignoreEnvFile: true })",
    ),
    ("apps/api/v2/.env", "PORT=2\n"),
    ("apps/api/v2/.env.example", "PORT=\n"),
    (
        "packages/ui/package.json",
        r#"{"name": "@acme/ui", "exports": {".": "./index.ts"},
            "peerDependencies": {"next": "15"}}"#,
    ),
    (
        "packages/db/package.json",
        r#"{"name": "@acme/db", "dependencies": {"@acme/config": "*"}}"#,
    ),
    (
        "packages/config/package.json",
        r#"{"name": "@acme/config"}"#,
    ),
    (
        "packages/cli/templates/next/package.json",
        r#"{"name": "template"}"#,
    ),
    ("packages/cli/templates/next/next.config.js", ""),
];

#[test]
fn finds_the_apps_of_a_monorepo() {
    let (_dir, workspace) = workspace(MONOREPO);
    assert_eq!(workspace.kind, Some(WorkspaceKind::Turborepo));
    assert_eq!(dirs(&workspace, true), ["apps/api/v2", "apps/web"]);
    let libraries = ["", "packages/config", "packages/db", "packages/ui"];
    assert_eq!(dirs(&workspace, false), libraries);

    let framework = |app: &str| {
        workspace
            .app(app)
            .unwrap()
            .framework
            .map(|it| it.id.as_str())
    };
    assert_eq!(framework("web"), Some("next"));
    assert_eq!(framework("api/v2"), Some("nestjs"));
    // Neither a compose file at the root nor a peer dependency makes a framework.
    assert_eq!(framework("."), None);
    assert_eq!(framework("packages/ui"), None);

    let web = workspace.app("@acme/web").unwrap();
    assert_eq!(web.uses, ["packages/config", "packages/db", "packages/ui"]);
}

#[test]
fn knows_which_env_files_each_app_loads() {
    let (_dir, workspace) = workspace(MONOREPO);
    let web = workspace.app("web").unwrap();
    let expected = AppEnvFile {
        path: ".env".to_owned(),
        reason: LoadReason::Code {
            file: "apps/web/next.config.ts".to_owned(),
        },
        link_to: None,
    };
    assert_eq!(web.env_files, [expected]);
    assert_eq!(loaded(&workspace, "api/v2"), ["apps/api/v2/.env"]);
    assert_eq!(loaded(&workspace, "."), [".env"]);
    assert_eq!(loaded(&workspace, "packages/ui"), Vec::<String>::new());

    assert_eq!(web.example.as_deref(), Some(".env.example"));
    let api = workspace.app("api-v2").unwrap();
    assert_eq!(api.example.as_deref(), Some("apps/api/v2/.env.example"));
    let reason = LoadReason::Code {
        file: "apps/api/v2/src/main.ts".to_owned(),
    };
    assert_eq!(api.env_files[0].reason, reason);

    let value = |app: &App| {
        let port = workspace.variables_of(app, None).pop().unwrap();
        (port.entry.value.as_str().to_owned(), port.file.path.clone())
    };
    assert_eq!(value(web), ("1".to_owned(), ".env".to_owned()));
    let own = ("2".to_owned(), "apps/api/v2/.env".to_owned());
    assert_eq!(value(api), own);
}

#[test]
fn starts_anywhere_in_the_repository() {
    let dir = project(MONOREPO);
    let inside = dir.path().join("apps/web/src/lib");
    fs::create_dir_all(&inside).unwrap();
    let workspace = Workspace::discover(&inside).unwrap();
    assert_eq!(workspace.root, canonical(dir.path()));
    assert_eq!(workspace.app_at(&inside).unwrap().dir, "apps/web");
    // At the root, commands look at every app.
    assert!(workspace.app_at(dir.path()).is_none());
    let file = workspace.app_for_path("packages/db/src/index.ts").unwrap();
    assert_eq!(file.dir, "packages/db");
    assert_eq!(workspace.app_for_path("README.md").unwrap().dir, "");
    assert!(workspace.app("nope").is_none());

    // A repository counts as the root also without a workspace tool.
    let plain = project(&[
        ("api/go.mod", "module x\n"),
        ("api/main.go", "package main\n"),
        ("web/index.html", ""),
        ("web/vite.config.ts", ""),
        (
            "web/package.json",
            r#"{"name": "web", "devDependencies": {"vite": "7"}}"#,
        ),
    ]);
    fs::create_dir(plain.path().join(".git")).unwrap();
    let workspace = Workspace::discover(&plain.path().join("web")).unwrap();
    assert_eq!(workspace.root, canonical(plain.path()));
    assert_eq!(workspace.kind, None);
    assert_eq!(dirs(&workspace, true), ["api", "web"]);
}

#[test]
fn a_single_project_is_one_app() {
    let (dir, workspace) = workspace(&[
        (
            "package.json",
            r#"{"name": "shop", "dependencies": {"next": "15"}}"#,
        ),
        ("compose.yaml", "services: {}\n"),
        (".env", "A=1\nB=${A}2\n"),
        (".env.local", "A=3\n"),
        (".env.production", "A=4\n"),
    ]);
    let app = workspace.app_at(dir.path()).unwrap();
    assert_eq!((app.name.as_str(), app.dir.as_str()), ("shop", ""));
    assert_eq!(app.framework.unwrap().id, "next");
    assert_eq!(loaded(&workspace, "shop"), [".env.local", ".env"]);
    let production = workspace.env_files_of(app, Some("production"));
    let paths: Vec<&str> = production.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, [".env.local", ".env.production", ".env"]);

    let variables = workspace.variables_of(app, None);
    assert_eq!(variables[0].file.path, ".env.local");
    assert_eq!(variables[0].overridden[0].path, ".env");
    let values = workspace.values_of(app, None, &|_| None);
    assert_eq!(values["B"].as_str(), "32");
}

#[test]
fn knows_which_library_reads_a_file() {
    let (_dir, workspace) = workspace(&[
        (
            "web/package.json",
            r#"{"name": "web", "dependencies": {"next": "15", "vite": "8"}}"#,
        ),
        ("web/next.config.js", ""),
        ("page/package.json", r#"{"devDependencies": {"vite": "8"}}"#),
        ("page/index.html", ""),
        (
            "tested/package.json",
            r#"{"devDependencies": {"vite": "8"}}"#,
        ),
        ("tested/Dockerfile", ""),
        ("worker/package.json", r#"{"name": "worker"}"#),
        ("worker/wrangler.toml", "name = \"worker\"\n"),
        ("shop/manage.py", ""),
        ("shop/requirements.txt", "django\npython-dotenv\n"),
        ("blog/manage.py", ""),
        ("blog/requirements.txt", "django\ndjango-environ\n"),
        (
            "blog/compose.yaml",
            "services:\n  db:\n    env_file: db.env\n",
        ),
        ("blog/db.env", "A=1\n"),
    ]);
    let loader = |app: &str, path: &str| workspace.app(app).unwrap().loader(path);
    assert_eq!(loader("web", "web/.env"), Some(Loader::Next));
    assert_eq!(loader("page", "page/.env"), Some(Loader::Vite));
    assert_eq!(loader("tested", "tested/.env"), None);
    assert_eq!(loader("worker", "worker/.env"), Some(Loader::Wrangler));
    assert_eq!(loader("worker", "worker/.dev.vars"), Some(Loader::Dotenv));
    assert_eq!(loader("shop", "shop/.env"), Some(Loader::PythonDotenv));
    assert_eq!(loader("blog", "blog/.env"), None);
    assert_eq!(loader("blog", "blog/db.env"), Some(Loader::Compose));
}

#[test]
fn a_compose_stack_is_an_app_when_nothing_else_is_there() {
    let (_dir, workspace) = workspace(&[
        ("api/pyproject.toml", "[project]\nname = \"api\"\n"),
        (
            "api/app.py",
            "from dotenv import load_dotenv\n\nload_dotenv()\n",
        ),
        ("docker/.env", "TAG=1\n"),
        ("docker/envs/db.env", "PASSWORD=x\n"),
        ("docker/envs/web.env", "URL=x\n"),
        ("docker/envs/web.defaults", "URL=y\n"),
        (
            "docker/compose.yaml",
            "x-shared: &shared\n  env_file:\n    - path: ./envs/db.env\n      required: false\n\
             services:\n  api:\n    <<: *shared\n    build: ../api\n  web:\n    image: web\n    \
             env_file: [envs/web.defaults, envs/web.env, envs/missing.env]\n",
        ),
        ("web/requirements.txt", "flask\n"),
    ]);
    assert_eq!(dirs(&workspace, true), ["api", "docker"]);
    let docker = workspace.app("docker").unwrap();
    assert_eq!(docker.framework.unwrap().id, "docker-compose");
    let expected = [
        "docker/.env",
        "docker/envs/web.env",
        "docker/envs/web.defaults",
    ];
    assert_eq!(loaded(&workspace, "docker"), expected);
    let defaults = workspace.env_file("docker/envs/web.defaults").unwrap();
    assert!(!defaults.is_example());
    // The api service is built from the api folder.
    assert_eq!(loaded(&workspace, "api"), ["docker/envs/db.env"]);
}

#[test]
fn reads_scripts() {
    let (_dir, workspace) = workspace(&[
        (
            "package.json",
            r#"{"workspaces": ["*"], "scripts": {"dev": "dotenv -e .env.shared.env -- turbo dev"}}"#,
        ),
        (".env", "A=1\n"),
        (".env.test", "A=1\n"),
        (".env.shared.env", "A=1\n"),
        (
            "web/package.json",
            r#"{"name": "web", "dependencies": {"next": "15"}, "scripts": {
                "dev": "CHUNK=1 dotenv -e ../.env -v X=1 -- next dev",
                "db:seed": "dotenv -e .env.seed -- tsx seed.ts",
                "test": "dotenv -e ../.env.test -- vitest", "start": "next start"}}"#,
        ),
        ("web/.env.local", "A=1\n"),
        ("web/.env.seed", "A=1\n"),
        (
            "db/package.json",
            r#"{"name": "db", "exports": {}, "scripts": {"push": "dotenv -e ../.env -- prisma"}}"#,
        ),
        (
            "worker/package.json",
            r#"{"name": "worker", "scripts": {
                "start": "node --env-file=.env --env-file ../.env server.js"}}"#,
        ),
        ("worker/.env", "A=1\n"),
    ]);
    let web = workspace.app("web").unwrap();
    let reason = LoadReason::Script {
        file: "web/package.json".to_owned(),
        script: "dev".to_owned(),
    };
    assert_eq!(web.env_files[0].reason, reason);
    let expected = [".env", ".env.shared.env", "web/.env.local"];
    assert_eq!(loaded(&workspace, "web"), expected);
    // Nothing else says what a library loads.
    assert_eq!(loaded(&workspace, "db"), [".env", ".env.shared.env"]);
    // Node: the last --env-file wins.
    let expected = [".env", "worker/.env", ".env.shared.env"];
    assert_eq!(loaded(&workspace, "worker"), expected);
}

#[test]
fn reads_paths_in_code() {
    let cases = [
        (
            "next.config.js",
            "require('dotenv').config({ path: '../../.env' })",
        ),
        (
            "vite.config.mts",
            "import dotenv from 'dotenv'\n\
             dotenv.config({ path: path.join(__dirname, '..', '..', '.env'), quiet: true })",
        ),
        (
            "src/env.ts",
            "import { config } from \"dotenv\";\nconst envPath = path.resolve(process.cwd(), \
             \"../..\", \".env\");\nconfig({ path: envPath });",
        ),
        (
            "src/config/index.ts",
            "import 'dotenv'\nconfig({ path: fileURLToPath(new URL('../../../../.env', \
             import.meta.url)) })",
        ),
        ("server.js", "process.loadEnvFile(`../../.env`)"),
        (
            "src/app.module.ts",
            "ConfigModule.forRoot({\n  isGlobal: true,\n  envFilePath: ['.env.nope', \
             '../../.env'],\n})",
        ),
        (
            "src/config.ts",
            "forRoot({\n  envFilePath: [\n    `.env.${process.env.NODE_ENV}`,\n    \
             \"../../.env\",\n  ],\n})",
        ),
        ("vite.config.ts", "export default { envDir: '../..' }"),
        ("next.config.mjs", "loadEnvConfig(process.cwd() + '/../..')"),
        (
            "src/shop/server/app_config.py",
            "class Settings:\n    env_file = (\"nope/.env\", \"../../.env\")",
        ),
        (
            "app.py",
            "load_dotenv(Path(__file__).parent.parent.parent / '.env')",
        ),
        (
            "main.py",
            "load_dotenv(dotenv_path=Path(__file__).parent / '..' / '../.env')",
        ),
        (
            "src/settings.py",
            "BASE_DIR = 1\nread_env(os.path.join(BASE_DIR, '../../.env'))",
        ),
        (
            "manage.py",
            "from dotenv import load_dotenv\nload_dotenv(override=True)",
        ),
        ("main.go", "err := godotenv.Load(\"../../.env\")"),
    ];
    for (file, code) in cases {
        let path = format!("apps/app/{file}");
        let (_dir, workspace) = workspace(&[
            ("apps/app/package.json", r#"{"name": "app"}"#),
            (path.as_str(), code),
            (".env", "A=1\n"),
        ]);
        assert_eq!(loaded(&workspace, "app"), [".env"], "{file}: {code}");
    }
}

#[test]
fn a_file_elsewhere_replaces_the_one_in_the_folder() {
    let js = "import dotenv, { config } from 'dotenv'\ndotenv.config({ path: '../../.env' })\n";
    let alias = "import { config as load } from 'dotenv'\nload({ path: '../../.env' })\n";
    let also = |start: &str, more: &str| format!("{start}{more}");
    let python = "load_dotenv('../../.env')\n";
    let ruby = "Dotenv.load('../../.env')\n";
    let nest = "ConfigModule.forRoot({ envFilePath: '../../.env' })";
    let cases = [
        // The file, its code, and whether something still loads the file in the folder.
        ("src/env.ts", also(js, ""), false),
        ("src/env.ts", also(alias, ""), false),
        ("src/app.module.ts", also(nest, ""), false),
        (
            "server.js",
            "process.loadEnvFile('../../.env')".to_owned(),
            false,
        ),
        ("main.py", also(python, ""), false),
        ("main.go", "godotenv.Load(\"../../.env\")".to_owned(), false),
        ("app.rb", also(ruby, ""), false),
        (
            "app.rb",
            "Dotenv.load File.expand_path('../../../.env', __FILE__)".to_owned(),
            false,
        ),
        ("src/env.ts", also(js, "dotenv.config()"), true),
        ("src/env.ts", also(js, "config({ path: own() })"), true),
        ("src/env.ts", also(js, "import 'dotenv/config'"), true),
        ("src/env.ts", also(alias, "load({ quiet: true })"), true),
        ("main.py", also(python, "load_dotenv()"), true),
        ("app.rb", also(ruby, "require 'dotenv/load'"), true),
        // It sets up a tool and not the app.
        ("drizzle.config.ts", also(js, ""), true),
    ];
    for (file, code, has_own) in cases {
        let path = format!("apps/app/{file}");
        let (_dir, workspace) = workspace(&[
            (
                "apps/app/package.json",
                r#"{"name": "app", "dependencies": {"dotenv": "17"}}"#,
            ),
            (path.as_str(), code.as_str()),
            (".env", "A=1\n"),
            ("apps/app/.env", "B=1\n"),
        ]);
        let mut found = loaded(&workspace, "app");
        found.sort();
        let expected = [".env", "apps/app/.env"];
        let expected = &expected[..1 + usize::from(has_own)];
        assert_eq!(found, expected, "{file}: {code}");
    }

    // Next.js reads the files of its folder whatever the config says.
    let (_dir, workspace) = workspace(&[
        (
            "apps/app/package.json",
            r#"{"name": "app", "dependencies": {"next": "16", "dotenv": "17"}}"#,
        ),
        ("apps/app/src/env.ts", js),
        (".env", "A=1\n"),
        ("apps/app/.env", "B=1\n"),
    ]);
    assert_eq!(loaded(&workspace, "app"), ["apps/app/.env", ".env"]);
    assert_eq!(workspace.app("app").unwrap().file_elsewhere(), None);
}

#[test]
fn a_later_file_of_a_compose_service_wins() {
    let compose = "services:\n  web:\n    env_file: [.env, web.env]\n";
    let next = r#"{"name": "web", "dependencies": {"next": "16"}}"#;
    let cases = [
        (("README.md", ""), ["web.env", ".env"]),
        // On this computer, Next.js reads its own files and nobody the other one.
        (("package.json", next), [".env", "web.env"]),
    ];
    for (file, expected) in cases {
        let (_dir, workspace) = workspace(&[
            ("compose.yaml", compose),
            (".env", "A=1\n"),
            ("web.env", "A=2\n"),
            file,
        ]);
        assert_eq!(loaded(&workspace, "."), expected, "{file:?}");
    }
}

#[test]
fn ignores_test_setup_and_unknown_paths() {
    let (_dir, workspace) = workspace(&[
        ("apps/app/package.json", r#"{"name": "app"}"#),
        (
            "apps/app/playwright.config.ts",
            "require('dotenv').config({ path: '../../.env.e2e' })",
        ),
        (
            "apps/app/index.ts",
            "import dotenv from 'dotenv'\ndotenv.config({ path: `.env.${process.env.STAGE}` })\n\
             dotenv.config({ path: `.env.${process.env.NODE_ENV}` })\n\
             dotenv.config({ path: somewhere(), override: true })\nsetCookie({ path: '/' })",
        ),
        (
            "apps/app/server.ts",
            "// require('dotenv').config({ path: '.env.old' })\n\
             /* process.loadEnvFile('.env.old') */",
        ),
        (
            "apps/app/main.py",
            "# load_dotenv('.env.old')\nurl = 'https://example.test/#x'",
        ),
        ("apps/app/.env.development", "A=1\n"),
        ("apps/app/.env.old", "A=1\n"),
        ("apps/app/.env.prod", "A=1\n"),
        (".env.e2e", "A=1\n"),
    ]);
    let expected = ["apps/app/.env.development"];
    assert_eq!(loaded(&workspace, "app"), expected);
}

#[test]
fn nx_loads_the_root_files_for_every_project() {
    let (_dir, workspace) = workspace(&[
        ("nx.json", "{}"),
        ("package.json", "{}"),
        (".env", "A=1\n"),
        ("apps/shop/package.json", r#"{"name": "shop"}"#),
        ("apps/shop/.env", "A=2\n"),
    ]);
    assert_eq!(loaded(&workspace, "shop"), ["apps/shop/.env", ".env"]);
    let app = workspace.app("shop").unwrap();
    assert_eq!(app.env_files[1].reason, LoadReason::Workspace);
}

#[cfg(unix)]
#[test]
fn a_linked_file_counts_once() {
    let dir = project(MONOREPO);
    let link = dir.path().join("packages/db/.env");
    std::os::unix::fs::symlink("../../.env", link).unwrap();
    let link = dir.path().join("apps/web/.env");
    std::os::unix::fs::symlink("../../.env", link).unwrap();
    let workspace = Workspace::discover(dir.path()).unwrap();
    let web = workspace.app("web").unwrap();
    assert_eq!(web.env_files.len(), 1);
    assert_eq!(web.env_files[0].path, "apps/web/.env");
    assert_eq!(web.env_files[0].real_path(), ".env");
    assert_eq!(web.env_files[0].reason, LoadReason::Framework);
    assert_eq!(loaded(&workspace, "packages/db"), ["packages/db/.env"]);
}

#[test]
fn names_workspace_tools() {
    type Files = &'static [(&'static str, &'static str)];
    let cases: [(Files, Option<WorkspaceKind>); 9] = [
        (&[("package.json", "{}")], None),
        (
            &[("pnpm-workspace.yaml", "onlyBuiltDependencies: []\n")],
            None,
        ),
        (
            &[("pnpm-workspace.yaml", "packages:\n  - apps/*\n")],
            Some(WorkspaceKind::Pnpm),
        ),
        (
            &[("package.json", r#"{"workspaces": ["a"]}"#)],
            Some(WorkspaceKind::Npm),
        ),
        (
            &[
                ("package.json", r#"{"workspaces": ["a"]}"#),
                ("bun.lock", ""),
            ],
            Some(WorkspaceKind::Bun),
        ),
        (
            &[
                ("package.json", r#"{"workspaces": ["a"]}"#),
                ("yarn.lock", ""),
            ],
            Some(WorkspaceKind::Yarn),
        ),
        (
            &[("Cargo.toml", "[workspace]\nmembers = []\n")],
            Some(WorkspaceKind::Cargo),
        ),
        (&[("go.work", "go 1.22\n")], Some(WorkspaceKind::Go)),
        (
            &[("pyproject.toml", "[tool.uv.workspace]\nmembers = []\n")],
            Some(WorkspaceKind::Uv),
        ),
    ];
    for (files, kind) in cases {
        let (_dir, workspace) = workspace(files);
        assert_eq!(workspace.kind, kind, "{files:?}");
    }
}

#[test]
fn knows_a_project_from_any_other_folder() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "shop/src/deep/notes.txt", "");
    let deep = dir.path().join("shop/src/deep");
    assert!(!has_project(&deep));
    write(dir.path(), "shop/go.mod", "module shop\n");
    assert!(has_project(&deep));
    assert!(!has_project(dir.path()));
    if let Some(home) = std::env::var_os("HOME") {
        assert!(!has_project(Path::new(&home)), "also not when it is in git");
    }
}

#[test]
fn rejects_missing_folders() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(matches!(
        Workspace::discover(&missing),
        Err(EnvFilesError::NotADirectory(_))
    ));
}
