# Contributing

Thank you for helping. The rules every change follows are in [AGENTS.md](AGENTS.md); in short:

1. Open an issue first for anything larger than a fix, so the design can be agreed.
2. Work on a branch and open a pull request against `main`. Direct pushes are not accepted.
3. Run `make check` before every push; CI runs it and the heavier checks.
4. Update the README, `docs/` and `CHANGELOG.md` with the change.
5. New dependencies must pass both cargo-deny policies (`make deny`): permissive licences only
   in the libraries.

Security issues go through the private channel in [SECURITY.md](SECURITY.md), not an issue.
