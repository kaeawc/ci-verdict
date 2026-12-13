#!/usr/bin/env bash
# After a red push to main: what `ci-verdict main` says about it, added to the run's summary. It needs the last push
# that was green, the log of each failed job, the history in between, and how the merges passed on their pull requests.
#
# Env: GITHUB_REPOSITORY, GITHUB_REF, GITHUB_SHA, GITHUB_RUN_ID, GITHUB_WORKFLOW_REF, GH_TOKEN; BRANCH, the default one;
# WORKFLOW (a file name) for another workflow than the running one; GITHUB_STEP_SUMMARY when set. `ci-verdict` is on PATH.
set -euo pipefail

if [[ "$GITHUB_REF" != "refs/heads/$BRANCH" ]]; then
  echo "::warning title=red-main::this is $GITHUB_REF and not $BRANCH, so there is no report"
  exit 0
fi

REPO=$GITHUB_REPOSITORY SHA=$GITHUB_SHA RUN_ID=$GITHUB_RUN_ID
# owner/repo/.github/workflows/ci.yml@refs/heads/main
WORKFLOW=${WORKFLOW:-$(basename "${GITHUB_WORKFLOW_REF%%@*}")}

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

# The failed jobs. One that ran out of time may count as cancelled. The job that runs this has no conclusion yet.
gh api --paginate "repos/$REPO/actions/runs/$RUN_ID/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion == "failure" or .conclusion == "timed_out" or .conclusion == "cancelled") | "\(.id) \(.name)"' >"$dir/jobs"
args=()
while read -r id job; do
  # Not `gh run view`: this run isn't over. An older gh has no such flag, and needs none.
  gh api --allow-escape-sequences "repos/$REPO/actions/jobs/$id/logs" >"$dir/$id.log" ||
    gh api "repos/$REPO/actions/jobs/$id/logs" >"$dir/$id.log" || { echo "::warning::no log of $job"; continue; }
  # `--log` takes JOB=FILE.
  args+=(--log "${job//=/:}=$dir/$id.log")
done <"$dir/jobs"
((${#args[@]})) || { echo "::warning::no failed job has a log"; exit 0; }

# The token goes through the environment: an argument could be read by any process.
GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.https://github.com/.extraheader \
  GIT_CONFIG_VALUE_0="AUTHORIZATION: basic $(printf 'x-access-token:%s' "$GH_TOKEN" | base64 | tr -d '\n')" \
  git clone --quiet --bare "https://github.com/$REPO" "$dir/repo"

# The newest green push before this one. A rerun of an old run may find newer ones.
base=""
greens=$(gh api "repos/$REPO/actions/workflows/$WORKFLOW/runs?branch=$BRANCH&event=push&status=success&per_page=100" --jq '.workflow_runs[].head_sha')
for sha in $greens; do
  if [[ "$sha" != "$SHA" ]] && git -C "$dir/repo" merge-base --is-ancestor "$sha" "$SHA"; then base=$sha; break; fi
done
[[ -n "$base" ]] || { echo "::warning::no green push to $BRANCH to compare with"; exit 0; }

# Only a help: without it, the report doesn't say how the merges passed.
if gh pr list --repo "$REPO" --state merged --base "$BRANCH" --limit 60 --json number,mergeCommit,statusCheckRollup >"$dir/prs.json"; then
  with_prs=(--prs "$dir/prs.json")
else
  with_prs=()
fi

cd "$dir/repo"
report() { ci-verdict main --base "$base" --head "$SHA" --workflow "$WORKFLOW" "${args[@]}" "$@" >"$dir/report"; }
report ${with_prs[@]+"${with_prs[@]}"} || report
cat "$dir/report" >>"${GITHUB_STEP_SUMMARY:-/dev/stdout}"
