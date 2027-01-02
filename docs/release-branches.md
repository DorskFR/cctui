# Release branches

Work lands on the open release branch `X.Y.Z`. Betas are tagged on it. The stable
release is tagged on `main`, after the branch was merged there.

| Branch              | Takes                                                    | Held by                                                    |
|---------------------|----------------------------------------------------------|------------------------------------------------------------|
| `main`              | pull requests from a release branch of this repository   | ruleset [`main`](./rulesets/main.json)                     |
| the open `X.Y.Z`    | pull requests                                            |                                                            |
| a released `X.Y.Z`  | nothing: no push, no merge, no force push, no deletion   | ruleset [`final releases`](./rulesets/final-releases.json) |

Both rulesets have an empty bypass list, so they hold for administrators too. In an
emergency an administrator sets a ruleset to "Disabled" in the repository settings and
back to "Active" afterwards.

## The check on main

GitHub has no rule for the source of a pull request. The ruleset requires the job
`release branch into main` of `.github/workflows/main-source.yml`, which compares the
repository and the name of the source branch. GitHub takes the workflow from the pull
request merged with `main`, so a release branch brings it along. Where the file is
missing, the check never reports and the pull request stays blocked.

## Closing a release

1. `scripts/release-line.sh close X.Y.Z NEXT --keep PR` opens `NEXT` at the head of
   `X.Y.Z` with the version `NEXT-beta.1`, so the first beta needs only its tag. It moves
   the open pull requests there and leaves a comment on each. `PR` is the
   release pull request, if it is open already. From here on only that one goes into
   `X.Y.Z`.
2. The release pull request sets the version and runs
   `scripts/release-line.sh dependabot NEXT`. Dependabot reads its settings from `main`
   only, so the line has to arrive there with this release.
3. Merge `X.Y.Z` into `main`, tag `vX.Y.Z` and wait for the stable release.
4. `scripts/release-line.sh lock X.Y.Z` adds the branch to `final releases`. It refuses
   while the release is a draft or a pre-release.
5. Merge `main` into `NEXT` through a pull request. The version lines conflict;
   keep those of `NEXT`.

A later repair takes the next patch number, on a branch from the released tag.

Dependabot opens security updates against `main` whatever `target-branch` says. Change
their base to the open release branch.

## Changing the rulesets

The files in `docs/rulesets` are what was sent to GitHub. `final-releases.json` has the
list of branches it started with; GitHub has the current one.

```sh
gh api repos/OWNER/REPO/rulesets --jq '.[] | "\(.id) \(.name)"'
gh api -X PUT repos/OWNER/REPO/rulesets/ID --input docs/rulesets/main.json
```
