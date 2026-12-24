# CLAUDE.md

**Read [AGENTS.md](AGENTS.md) first.** It is the shared, authoritative brief for
every agent working in this repo — runtime architecture, persistence rules,
attribution principles, mod policy, and the build/deploy/reload commands. Then
read the task-relevant docs it names.

The development workflow doc is [`.codex/skills/dev-work/SKILL.md`](.codex/skills/dev-work/SKILL.md).
The `.codex/` path is historical: **that workflow applies to Claude sessions
too.** Branch/commit/push cadence, the deploy-and-reload loop, and the log checks
in it are all expected here.

## Forgejo workflow

The repository home is `https://forgejo.romaine.life/romaine-life/spirelens`.
While CI is off (kb `ci-off-while-bootstrapping-anvil`), there are no PRs and no CI runs:
build and test locally (AGENTS.md's commands), then land straight on main: rebase on
origin/main, `git push origin HEAD:main`. This supersedes the GitHub PR commands in the
historical dev-work document; `pull-request` is ix's alone. GitHub is a push mirror.
With CI on, pipeline-templates' suites (`dotnet`, `rust` and `release`, set in its
`fleet.json`) check PRs, and a merge releases the signed package as the next `v0.5.N`;
`.forgejo/workflows/released.yml` then uploads that release to the Workshop. While it is off,
the session that lands a change also releases it by hand as the next `v0.5.N` Forgejo release,
mirroring the release suite (pipeline-templates `suites/release`, `suites/dotnet`,
`suites/rust`). Work the route out yourself from those, `docs/steam-workshop-publishing.md`
and the kb; don't hand Nelson a string of questions about it (Nelson, 2026-12-20: "im really
fucking tired of getting asked a million questions for this"). **Never upload to the Steam
Workshop unless Nelson asks for it** (2026-12-20: "no workshop until i ask").
home-sync is dead, so nothing delivers a release: install it on this PC yourself in the same
session. Copy the release zips into the game's `mods\SpireLens` and `mods\BaseLib`; move a DLL the
running game has locked to `.old` first. Then hot-reload Core.
**Releases are Linux only** (Nelson, 2026-12-24: no PC runs Windows any more). The mod's zips keep
their `-windows` names, since the same files work on Linux, and are signed as before: a PC reads the
certificate as `~/.local/lib/openbao/README.txt` says. There is no Windows `spirelens-db`.
**`spirelens-db` gets a new version only when its code changes** (Nelson, 2026-12-21). Take the
version V that the last release's `spirelens-db-linux-amd64` reports (`--version`; it can be
older than that release) and run `git diff --quiet V HEAD -- src Cargo.toml Cargo.lock .cargo`. No
difference: don't build it; attach that same file, byte for byte, to the new release. Otherwise build
it as the new `v0.5.N`, with `VERSION`, `GITHUB_REPOSITORY`, `GITHUB_SERVER_URL` and `BUILD_TIME`
(Unix seconds) set, which it stamps into itself. Run the same check from the version installed on
this PC, and install only on a difference, as `~/.local/bin/spirelens-db`. The kb is
`genesis kb search <words>` (genesis is on PATH at `D:\Programs\genesis`).

## Non-negotiables that are easy to get backwards

- **Build, deploy, and hot-reload are yours to run, not the user's.** After a
  Core change, build to deploy it and then reload the running game through the
  bridge or the `reload_spirelens_core` MCP tool. Telling the user to press F5 is
  a defect. See **Useful Commands** in AGENTS.md.
- **Do not run tests or do live behavioral verification** unless the user asks in
  the current task. AGENTS.md **User-Owned Verification** overrides only the
  test/verification steps of the dev-work skill — it does not excuse you from the
  build/deploy/reload flow in that same skill.
- **Restart claims are evidence-based.** Never hand over a precautionary restart
  to cover your own uncertainty. AGENTS.md **Restart Claims** defines the only
  three allowed outcomes.
- **Recording something that did not happen is a defect, not a documented
  limitation.** Per-card and per-relic attribution *is* the product, so never
  ship run-total corruption with a note explaining it — and price the fix
  before concluding it is expensive. When a correctness precondition is
  missing, prefer blocking the action over letting it run and silently skewing
  the data.
- **New persisted fields are additive**, and need a `Fixtures/RunSchema` fixture
  plus `SchemaLoadingTests` assertions. See **When Changing Behavior** in
  AGENTS.md.
- **Read `docs/sts2-runtime-primer.md`** before touching card/relic attribution
  hooks, and add a note there when you add new attribution.
