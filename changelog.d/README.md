# Changelog fragments

A pull request doesn't edit `CHANGELOG.md`. Instead it adds one file here for each entry:

    changelog.d/<issue>.<section>.md          for example changelog.d/95.fixed.md
    changelog.d/<issue>.<section>.<n>.md      a second entry for the same issue and section

`<section>` is one of `added`, `changed`, `deprecated`, `removed`, `fixed` or `security`, the
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) sections. The file holds the entry as
one or more Markdown list items (`- ...`), wrapped like the rest of the changelog. It has no
heading, because the section comes from the file name.

CI (`changelog` in `.github/workflows/ci.yml`) fails a pull request that changes code under
`crates/` or `fuzz/`, or `Cargo.toml` or `Cargo.lock`, without adding a fragment. The release
pull request runs `python3 .github/scripts/changelog.py fold`, which moves every fragment under
`## Unreleased` in `CHANGELOG.md` and deletes the files.
