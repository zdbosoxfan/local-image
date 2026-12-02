#!/usr/bin/env bash
# Runs `cargo xtask auto-port` and delivers what it made: each auto-port/<repo> branch with commits
# past origin/main is pushed to origin and has one draft pull request, opened, or given the new
# report as its body when one is open. Nothing is merged or marked ready for review. When
# auto-port fails (any exit but 0, or 4 for "some commits need help") nothing is pushed and the
# script exits with auto-port's status.
#
# Usage: scripts/auto-port-run.sh CHECKOUT [--limit N] [--no-push]
#
# --limit N walks at most N commits per upstream (auto-port's --limit). --no-push stops after
# auto-port and exits with its status (0, or 4 when some commits need help): the reports are
# written, nothing is pushed and no pull request is opened or edited.
# After opening or updating a pull request it writes its URL to <reports>/<repo>.pr. The owner
# runs this by hand, or from the updater window (`cargo updater`); nothing runs it on a schedule.
#
# CHECKOUT is a checkout kept for this script alone, such as `git worktree add --detach
# ~/local-image-auto-port origin/main`: auto-port needs a clean tree and switches branches. Each
# run first moves that checkout to the newest origin/main and restarts from the script found there,
# so the tools, the ledger and this script always come from main, not from the commit the checkout
# was made on. It needs git with push access to origin, gh logged in (`gh repo set-default` once if
# the checkout has several remotes), and cargo, or the command named by $LOCAL_IMAGE_CARGO (else
# $CARGO), with network access: the xtask alias builds offline, so each run first downloads what
# main's Cargo.lock names. A run that was stopped part way may leave a port half applied: when the
# checkout is detached or on an auto-port/* branch, as runs leave it, the next run drops that first.
#
# A branch on origin is replaced only when that loses nothing: it is missing, the new branch or
# origin/main contains it, or it is what this checkout last pushed (refs/auto-port-pushed/<repo>;
# auto-port rewrites a branch when it drops a port that broke tests, and cuts it again from
# origin/main when main moved on without merging it). A branch with commits someone
# else pushed is left as it is, and the script exits 1 after delivering the others.
set -euo pipefail

usage() {
  echo "usage: $0 CHECKOUT [--limit N] [--no-push]  (CHECKOUT is kept for this script; it is moved to origin/main)" >&2
  exit 2
}
[ $# -ge 1 ] || usage
checkout=$1
shift
limit=
push=1
while [ $# -gt 0 ]; do
  case $1 in
    --limit)
      [ $# -ge 2 ] && [ -n "$2" ] && [ -z "${2//[0-9]/}" ] || usage
      limit=$2
      shift 2
      ;;
    --no-push)
      push=
      shift
      ;;
    *) usage ;;
  esac
done
cd "$checkout"
if [ -z "${AUTO_PORT_RUN_ON_MAIN:-}" ]; then
  # Also in tools/updater/src/jobs.rs (TIDY).
  case $(git symbolic-ref --quiet --short HEAD) in ''|auto-port/*) git reset --quiet --hard && git clean --quiet -fd ;; esac
  git fetch --quiet origin main
  git checkout --quiet --detach origin/main
  # The flags go to the script found on main; ${args[@]+...} keeps bash 3.2's set -u quiet when
  # there are none.
  args=()
  [ -z "$limit" ] || args+=(--limit "$limit")
  [ -n "$push" ] || args+=(--no-push)
  AUTO_PORT_RUN_ON_MAIN=1 exec bash scripts/auto-port-run.sh "$PWD" ${args[@]+"${args[@]}"}
fi
cargo=${LOCAL_IMAGE_CARGO:-${CARGO:-cargo}}
# The ports build and test packages in this checkout's target/.
min_free_gb=${AUTO_PORT_MIN_FREE_GB:-150}
free_gb=$(($(df -Pk . | awk 'NR == 2 { print $4 }') / 1024 / 1024))
if [ "$free_gb" -lt "$min_free_gb" ]; then
  echo "only $free_gb GB free, under $min_free_gb GB; nothing run" >&2
  exit 1
fi

reports=target/upstream/auto-port-reports
rm -rf "$reports"
"$cargo" fetch --locked
"$cargo" xtask upstream-fetch
status=0
"$cargo" xtask auto-port --report "$reports" ${limit:+--limit "$limit"} || status=$?
if [ "$status" != 0 ] && [ "$status" != 4 ]; then
  echo "auto-port failed with exit $status; nothing pushed" >&2
  exit "$status"
fi
if [ -z "$push" ]; then
  echo "--no-push: reports in $reports; nothing pushed" >&2
  exit "$status"
fi

failed=0
for report in "$reports"/*.txt; do
  [ -e "$report" ] || continue
  repo=$(basename "$report" .txt)
  branch=auto-port/$repo
  if [ "$(git rev-list --count "origin/main..$branch")" = 0 ]; then
    continue
  fi
  theirs=$(git ls-remote origin "refs/heads/$branch" | cut -f1)
  last=$(git rev-parse --verify --quiet "refs/auto-port-pushed/$repo" || true)
  if [ -n "$theirs" ] && [ "$theirs" != "$last" ] \
    && ! git merge-base --is-ancestor "$theirs" "$branch" 2> /dev/null \
    && ! git merge-base --is-ancestor "$theirs" origin/main 2> /dev/null; then
    echo "origin's $branch is at $theirs, which this checkout did not push; left as it is" >&2
    failed=1
    continue
  fi
  git push --quiet --no-follow-tags --force-with-lease="refs/heads/$branch:$theirs" origin "refs/heads/$branch:refs/heads/$branch"
  git update-ref "refs/auto-port-pushed/$repo" "$branch"

  body=$reports/$repo.md
  {
    echo "Opened by scripts/auto-port-run.sh. Each Port commit is one upstream commit, tested on the packages it touches; Record commits add ledger rows. Review before merging."
    echo
    echo '```text'
    # Pull request bodies hold 65536 characters.
    head -c 60000 "$report"
    [ "$(wc -c < "$report")" -le 60000 ] || printf '\n[cut at 60000 characters]\n'
    echo '```'
  } > "$body"
  # --head matches only the branch name; a pull request from a fork's branch of that name is not ours.
  number=$(gh pr list --head "$branch" --state open --json number,isCrossRepository \
    --jq 'map(select(.isCrossRepository | not))[0].number // empty')
  if [ -n "$number" ]; then
    gh pr edit "$number" --body-file "$body"
    # The link only feeds the updater window; failing to read it stops no delivery.
    url=$(gh pr view "$number" --json url --jq .url) || url=
  else
    url=$(gh pr create --draft --base main --head "$branch" --title "Upstream auto-port: $repo" --body-file "$body")
  fi
  [ -z "$url" ] || echo "$url" > "$reports/$repo.pr"
done
exit "$failed"
