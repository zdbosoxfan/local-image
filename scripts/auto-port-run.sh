#!/usr/bin/env bash
# Runs `cargo xtask auto-port` and delivers what it made: each auto-port/<repo> branch with commits
# past origin/main is pushed to origin and has one draft pull request, opened, or given the new
# report as its body when one is open. Nothing is merged or marked ready for review. When
# auto-port fails (any exit but 0, or 4 for "some commits need help") nothing is pushed and the
# script exits with auto-port's status.
#
# Usage: scripts/auto-port-run.sh CHECKOUT
#
# CHECKOUT is a checkout kept for this script alone, such as `git worktree add --detach
# ~/local-image-auto-port origin/main`: auto-port needs a clean tree and switches branches. Each
# run first moves that checkout to the newest origin/main and restarts from the script found there,
# so the tools, the ledger and this script always come from main, not from the commit the checkout
# was made on. It needs git with push access to origin, gh logged in (`gh repo set-default` once if
# the checkout has several remotes), and cargo, or the command named by $CARGO, with network
# access: the xtask alias builds offline, so each run first downloads what main's Cargo.lock names.
# packaging/systemd and packaging/launchd hold the timers that run it; install one, on one machine.
#
# A branch on origin is replaced only when that loses nothing: it is missing, the new branch or
# origin/main contains it, or it is what this checkout last pushed (refs/auto-port-pushed/<repo>;
# auto-port rewrites a branch when it drops a port that broke tests, and cuts it again from
# origin/main when main moved on without merging it). A branch with commits someone
# else pushed is left as it is, and the script exits 1 after delivering the others.
set -euo pipefail

if [ $# != 1 ]; then
  echo "usage: $0 CHECKOUT  (a checkout kept for this script; it is moved to origin/main)" >&2
  exit 2
fi
cd "$1"
if [ -z "${AUTO_PORT_RUN_ON_MAIN:-}" ]; then
  git fetch --quiet origin main
  git checkout --quiet --detach origin/main
  AUTO_PORT_RUN_ON_MAIN=1 exec bash scripts/auto-port-run.sh "$PWD"
fi
cargo=${CARGO:-cargo}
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
"$cargo" xtask auto-port --report "$reports" || status=$?
if [ "$status" != 0 ] && [ "$status" != 4 ]; then
  echo "auto-port failed with exit $status; nothing pushed" >&2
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
  else
    gh pr create --draft --base main --head "$branch" --title "Upstream auto-port: $repo" --body-file "$body"
  fi
done
exit "$failed"
