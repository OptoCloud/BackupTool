# Development and releases

## Branches

- `develop` is the default branch. All work lands here, either committed directly or through a pull request. CI runs on every push and pull request, and every push to `develop` also builds the CLI and GUI for every platform as downloadable workflow artifacts (Actions → Build → the run → Artifacts).
- `master` holds released code only. It changes in exactly two ways: a pull request merged into it (`develop` → `master` for a release, or a hotfix branch), and the release commit that the Release workflow pushes. Never push to it directly.

Both branches are protected against force-pushes and deletion.

## Commit messages

Every commit needs a [Conventional Commits](https://www.conventionalcommits.org) prefix, because the changelog, the release notes and the automatic version bump are generated from them. CI rejects commits without one (merge commits are exempt).

| Prefix | Use for | Changelog section |
| --- | --- | --- |
| `feat:` | New user-facing behaviour | Features |
| `fix:` | Bug fixes | Bug fixes |
| `perf:` | Speed or memory improvements | Performance |
| `refactor:` | Code changes with no behaviour change | Refactoring |
| `docs:` | Documentation | Documentation |
| `test:` | Tests only | Tests |
| `build:` / `ci:` | Build scripts, workflows | Build and CI |
| `chore:` | Anything else (`chore(deps):` for dependency updates; Dependabot uses it) | Maintenance / Dependencies |

A scope is optional: `fix(gui): keep the progress bar visible`. Mark a breaking change with `!` (`feat!: archive format v4`) or a `BREAKING CHANGE:` footer.

To check your commits before pushing: `scripts/check-commits.sh origin/develop HEAD`.

## Versioning

The project has one version, set in `[workspace.package]` in the root `Cargo.toml`. Every crate inherits it, the GUI takes it from its `Cargo.toml` (`tauri.conf.json` has no version on purpose), and `crates/gui/frontend/package.json` is kept in step by `scripts/set-version.sh`. Never edit versions by hand; the Release workflow sets them.

Versions follow [SemVer](https://semver.org). The automatic bump makes a breaking change bump the major version, a `feat:` bump the minor version, and anything else bump the patch version. The first release, with no `v*` tag yet, is `v1.0.0` (`initial_tag` in `cliff.toml`).

## Making a release

1. Open a pull request from `develop` into `master` (title e.g. `Release`). Review what is going out, wait for CI, then merge it with **Create a merge commit** (not squash or rebase, so `master` stays an ancestor of `develop`).
2. Wait for the CI run that the merge starts on `master` to pass.
3. Go to **Actions → Release → Run workflow**, choose branch **master**, and pick the bump:
   - `auto` (normally right): worked out from the commit prefixes since the last release.
   - `patch`, `minor` or `major`: force that bump.
4. The workflow:
   1. refuses to run on any branch other than `master`, if CI has not passed for the commit, or if the tag already exists;
   2. sets the new version everywhere and regenerates `CHANGELOG.md` with [git-cliff](https://git-cliff.org) (configured in `cliff.toml`);
   3. commits `chore(release): vX.Y.Z` to `master`, tags it `vX.Y.Z`, and pushes both together;
   4. creates a **draft** GitHub release with that version's changelog section as the notes;
   5. builds the CLI (Linux x64/arm64, Windows, macOS arm64/x64) and the GUI (Linux, Windows, macOS universal) from the tag and attaches them to the draft;
   6. merges `master` back into `develop` so the version bump and changelog are not lost.
5. When the builds are done, open the draft under **Releases**, check the files and edit the notes if needed, then click **Publish release**.

If the workflow fails before the tag is pushed, nothing has changed: fix the cause and run it again. If a build fails after the tag is pushed, re-run the failed jobs from the run page; they attach to the same draft. If the workflow fails after the tag is pushed but before the builds start (for example while creating the draft release), run it again on `master` with **resume** set to the tag (e.g. `v1.2.3`): it skips the version bump and commit, creates or reuses the draft, builds, and merges back into `develop`. If the merge back into `develop` conflicts, merge it by hand: `git switch develop && git pull && git merge origin/master`.

## Hotfixes

When `develop` has changes that are not ready to ship but a release needs a fix:

1. Branch from `master`: `git switch -c hotfix/short-name origin/master`.
2. Commit the fix (`fix: ...`), push the branch and open a pull request into `master`. Merge it with a merge commit once CI passes.
3. Run the Release workflow on `master` with bump `patch`. It merges the fix back into `develop` as usual.

## Files involved

- `.github/workflows/release.yml`: the Release workflow.
- `.github/workflows/build.yml`: platform builds; runs on pushes to `develop` and is called by the Release workflow.
- `.github/workflows/ci.yml`: formatting, clippy, tests and the commit message check.
- `cliff.toml`: changelog format and how commit prefixes map to sections and version bumps.
- `.cliffignore`: commits from before the Rust rewrite, left out of the changelog.
- `scripts/set-version.sh`: sets the version in every file that records it.
- `scripts/check-commits.sh`: the commit message check.
