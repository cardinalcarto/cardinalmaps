# Development checks

The [Checks workflow](../.github/workflows/ci.yml) runs on pull requests and pushes to
`main`, independently of image publishing. It also supports manual runs in GitHub
Actions. The workflow and local hook use the same checked-in command:

```sh
scripts/check
```

To run only formatting checks, use `scripts/check --format-only`.
To run only selected groups, pass their names, for example:

```sh
scripts/check valinor flutter
```

| Group | Checks |
| --- | --- |
| `airmail`, `crates`, `poi_service`, `topo_pipeline`, `wof_service`, `valinor` | Rustfmt check and locked Cargo workspace tests (including doctests) |
| `flutter` | Authored Dart formatting, package tests, and host Rust bridge tests |
| `python` | Publish pytest suite and deployment/transit unittest suites |
| `go` | gofmt and `go test ./...` for the data pipeline and public origin |
| `java` | Spotless formatting and Maven tests for Planetiler |

Install Rust 1.98 with rustfmt, Flutter 3.47.9, Python 3.12,
`uv`, Go (the version in `data_pipeline/go.mod`), and JDK 25. Native library and
system package dependencies for Linux are listed in the workflow. Python currently
has no repository-wide formatter configured. Device integration tests, large-data
oracles, and ignored Rust tests are not part of these checks.

## Explore classifier weights

Install Git LFS before checking out the mobile app. The mobile builds and
`geocoder_flutter` Rust tests embed the [Explore classifier](../airmail/categorical/explore/README.md).
For an existing checkout, run `git lfs pull --include="crates/geocoder_flutter/models/explore.safetensors"`.
If you use the shared hook directory below, run `git lfs install --local`
after setting the hooks path so LFS can install its local upload hook.

## Install the pre-commit hook

From the repository root, run:

```sh
git config --local core.hooksPath .githooks
```

Git will then use the executable [pre-commit hook](../.githooks/pre-commit) directly
from the checkout, so there is no copy to keep in sync. The setting is local to this
clone. If you already use a custom hooks path, integrate `scripts/check` into your
existing hook instead (using `scripts/check --format-only`).

The hook checks the **working tree**, not an isolated copy of the staged files. Keep
that in mind when committing partially staged changes. It runs formatting checks
for every group; tests and native bridge builds are left to CI. The first run may
take time to fetch formatter dependencies. If a formatting check fails, the commit
is rejected; formatting checks do not reformat files.
For an exceptional commit, `git commit --no-verify` bypasses the local hook but not CI.
To uninstall it, run `git config --local --unset core.hooksPath`.
