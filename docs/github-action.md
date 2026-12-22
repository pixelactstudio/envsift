# GitHub Action

The EnvSift action runs `envsift check` on pull requests. It finds environment variables that
the code starts to read and that are not documented in `.env.example`, `.env.schema` or the team
files in `.envsift/`, and keeps one comment on the pull request up to date.

Only variable names are read and posted. Values never leave the runner.

## Usage

```yaml
name: Env check

on:
  pull_request:

permissions:
  contents: read
  pull-requests: write

jobs:
  envsift:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with:
          fetch-depth: 0
      - uses: pixelactstudio/envsift@v1
```

`fetch-depth: 0` lets the check find the merge base with the target branch. With a shallow
clone the action fetches the base branch and compares with its tip instead, which can list
variables that the base branch added in the meantime. Do not set `filter` there: the check reads the
old files, and does not let git load them later.

## Inputs

| Input          | Default               | Description                                            |
| -------------- | --------------------- | ------------------------------------------------------ |
| `version`      | `latest`              | EnvSift release to install, such as `1.2.0`.           |
| `args`         | (empty)               | Extra arguments for `envsift check`.                   |
| `github-token` | `${{ github.token }}` | Token used to create and update the comment.           |

The action downloads the release archive for the runner (Linux, macOS or Windows, x64 or
arm64) and verifies it against the release's `checksums.txt` before running it.

## The comment

The comment starts with the hidden marker `<!-- envsift-check -->`. Later runs edit that
comment instead of adding new ones. It lists:

- each new variable that is not documented, with the example file it belongs in, the file and line
  of its first use, where it runs (server, client) and whether the app stops without it,
- new variables that are documented already or that are optional, because a schema says so or the
  code has a default,
- names in example files that nothing reads any more, and new variables that `turbo.json` does not
  list. They do not fail the step,
- missing and extra variables on deploy platforms, when their tokens are set in the job
  environment (see `envsift drift`).

The step fails (exit code 1) when a new variable is undocumented or a platform drifted. The same
markdown goes to the job summary, and the lines with new variables get annotations.

## Several apps

In a repository with several apps, one run covers all of them, and each variable is compared with
the example file of the app that reads it. To give an app a step and a comment of its own, name it:

```yaml
      - uses: pixelactstudio/envsift@v1
        with:
          args: --app apps/web
```

The comment of such a run has its own marker, `<!-- envsift-check:apps/web -->`, so the runs do not
overwrite each other.

## Platform drift

Set a platform token in the job to include drift in the comment:

```yaml
      - uses: pixelactstudio/envsift@v1
        env:
          VERCEL_TOKEN: ${{ secrets.VERCEL_TOKEN }}
```

A checkout has no link to a Vercel or Netlify project, because their files are not in git. Name the
project with `VERCEL_PROJECT_ID` and `VERCEL_ORG_ID`, or with `NETLIFY_SITE_ID`, in the same place.

Every environment that is deployed is compared, so a variable that is only missing in previews fails
the step too. Tokens are used to list variable names. Values never appear in the comment.

## Running it locally

```sh
envsift check --base origin/main
envsift check --json
```

`--github-comment` needs `GITHUB_TOKEN`, `GITHUB_REPOSITORY` and `GITHUB_EVENT_PATH`, which
GitHub Actions sets. `GITHUB_API_URL` points it at GitHub Enterprise Server.

All flags are in the [command reference](./cli.md#envsift-check).
