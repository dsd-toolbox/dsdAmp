# `make check` runs what a change must pass before it is pushed (.github/scripts/check.sh).
# CI's lint job runs the same command. Heavier checks are CI jobs only (AGENTS.md).
# `make deny` runs cargo-deny with both licence policies (.github/scripts/deny.sh), as CI does.
.PHONY: check deny
check:
	@.github/scripts/check.sh
deny:
	@.github/scripts/deny.sh
