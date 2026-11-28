#!/bin/sh
# Applies this repository's protection settings with the GitHub CLI. Run it once
# after the first push, as an administrator; it is safe to run again.
#
#   sh .github/setup-repo.sh [owner/name]
set -eu

cd "$(dirname "$0")"
repo=${1:-$(gh repo view --json nameWithOwner -q .nameWithOwner)}

if ! gh api "repos/$repo/branches/main" >/dev/null 2>&1; then
    echo "setup-repo: $repo has no main branch yet; push first" >&2
    exit 1
fi

put() {
    gh api --silent -X PUT "repos/$repo/$1" --input -
}

echo "Repository settings"
gh api --silent -X PATCH "repos/$repo" --input - <<'JSON'
{
  "has_wiki": false,
  "allow_merge_commit": false,
  "allow_squash_merge": true,
  "allow_rebase_merge": true,
  "delete_branch_on_merge": true,
  "security_and_analysis": {
    "secret_scanning": { "status": "enabled" },
    "secret_scanning_push_protection": { "status": "enabled" }
  }
}
JSON

echo "Vulnerability alerts and private reporting"
gh api --silent -X PUT "repos/$repo/vulnerability-alerts"
gh api --silent -X PUT "repos/$repo/automated-security-fixes"
gh api --silent -X PUT "repos/$repo/private-vulnerability-reporting"

echo "Actions permissions"
put actions/permissions <<'JSON'
{ "enabled": true, "allowed_actions": "selected", "sha_pinning_required": true }
JSON
put actions/permissions/selected-actions <<'JSON'
{ "github_owned_allowed": true, "verified_allowed": false, "patterns_allowed": ["Swatinem/rust-cache@*"] }
JSON
put actions/permissions/workflow <<'JSON'
{ "default_workflow_permissions": "read", "can_approve_pull_request_reviews": false }
JSON
put actions/permissions/fork-pr-contributor-approval <<'JSON'
{ "approval_policy": "all_external_contributors" }
JSON

echo "Rulesets"
for file in rulesets/*.json; do
    name=$(sed -n 's/^  "name": "\(.*\)",$/\1/p' "$file")
    id=$(gh api "repos/$repo/rulesets" -q ".[] | select(.name == \"$name\") | .id")
    if [ -n "$id" ]; then
        gh api --silent -X PUT "repos/$repo/rulesets/$id" --input "$file"
    else
        gh api --silent -X POST "repos/$repo/rulesets" --input "$file"
    fi
    echo "  $name"
done

echo "Done: https://github.com/$repo/settings/rules"
