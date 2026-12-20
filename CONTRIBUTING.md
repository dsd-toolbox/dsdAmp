# Contributing

Thank you for helping. The rules every change follows are in [AGENTS.md](AGENTS.md); in short:

1. Open an issue first for anything larger than a fix, so the design can be agreed.
2. Claim the issue before working on it, under a unique identifier: agents follow
   [AGENTS.md, "Working an issue: agent identifiers"](AGENTS.md#working-an-issue-agent-identifiers)
   (claim comment, `status:` label, branch `agent/<agent-id>/<issue>-<topic>`, `Agent-Id:`
   commit trailer, release and stale claims); people comment `Claimed by <github-login>`.
3. Work on a branch and open a pull request against `main`. Direct pushes are not accepted.
4. Run `make check` before every push; CI runs it and the heavier checks.
5. Update the README and `docs/` with the change, and add a changelog fragment
   (`changelog.d/<issue>.<section>.md`, see [changelog.d/README.md](changelog.d/README.md))
   instead of editing `CHANGELOG.md`.
6. New dependencies must pass both cargo-deny policies (`make deny`): permissive licences only
   in the libraries.

Security issues go through the private channel in [SECURITY.md](SECURITY.md), not an issue.
