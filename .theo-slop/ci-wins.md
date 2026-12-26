# CI execution time

## One measured opportunity

Linux CI runs `nix develop --command cargo build --locked` immediately after the locked tests. Those integration tests already require the debug executable. A verbose post-test build reports Fresh for document-packet. Omitting the redundant command saves a median **0.108254 s** of Cargo execution in this VM. Keep the separate Nix package build and installed executable smoke test for the release profile and Poppler wrapper.

Ten sequential `cargo build --locked` wall times in seconds after the suite, all exit 0, with the environment and timer in baseline.json

```text
0.111403 0.077979 0.096400 0.080194 0.105105
0.165703 0.148089 0.119620 0.127231 0.126261
```

The estimate excludes runner queues and Nix shell startup. Nix is unavailable in this VM. Hosted savings are unmeasured. The small local saving and parity with Makefile justify documentation only.

## Workflow coverage

| Workflow | Concurrency | Timeout in minutes | Build coverage |
| --- | --- | --- | --- |
| ci.yml | Cancel older runs per ref, including PRs | 20 | Format, lint, dependency policy, tests, debug build, package and smoke test |
| ci-macos.yml | Cancel older runs per workflow and ref | 40 | Scheduled or manual lint, tests, package and smoke test |
| release.yml | Serialized manual releases | 45, 10, 30, 10 | Version check, tag, publication and GitHub release |

No workflow sets `--max-jobs 1` or installs CI tools with `cargo install`. Both CI jobs set two Cargo build jobs and two test threads. Nix supplies the tools. No explicit cross-run Cargo target, registry or Nix store cache is configured. The first test run took 90.269672 s with fetched dependencies and an empty target, versus 3.844145 s warm. The 86.425527 s gap includes compilation and local cache effects. A hosted cache estimate requires restore and upload timings, so this gap is excluded from the win count.

All action references use version release tags. Workflows and actions.lock remain unchanged.

WORKFLOW_ACTIONS_LOCK_NEEDED: no
