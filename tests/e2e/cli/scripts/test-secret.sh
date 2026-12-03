#!/usr/bin/env bash
# E2E tests for: cfgd secret
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
source "$SCRIPT_DIR/setup-cli-env.sh"

echo "=== cfgd secret tests ==="

# Tests extracted verbatim from run-exhaustive-tests.sh

begin_test "SEC01: secret --help"
run "${C[@]}" secret --help
if assert_ok && assert_contains "$OUTPUT" "encrypt" && assert_contains "$OUTPUT" "decrypt"; then
    pass_test "SEC01"
else fail_test "SEC01"; fi

begin_test "SEC02: secret init"
run "${C[@]}" secret init
if assert_ok; then
    pass_test "SEC02"
else fail_test "SEC02"; fi

if command -v age-keygen > /dev/null 2>&1 && command -v sops > /dev/null 2>&1; then
    # The age key goes in the default config dir cfgd resolves, which is the
    # scratch home's, redirected once in common/scratch-home.sh.
    CFGD_DEFAULT_DIR="$XDG_CONFIG_HOME/cfgd"
    mkdir -p "$CFGD_DEFAULT_DIR"
    CFGD_AGE_KEY="$CFGD_DEFAULT_DIR/age-key.txt"
    if [ ! -f "$CFGD_AGE_KEY" ]; then
        age-keygen -o "$CFGD_AGE_KEY" 2>/dev/null
    fi
    AGE_PUB=$(grep "public key:" "$CFGD_AGE_KEY" | awk '{print $NF}')
    cat > "$CFG/.sops.yaml" << SOPSEOF
creation_rules:
  - age: "$AGE_PUB"
SOPSEOF
    export SOPS_AGE_KEY_FILE="$CFGD_AGE_KEY"

    begin_test "SEC03: secret encrypt"
    mkdir -p "$CFG/secrets"
    cp "$CFG/.sops.yaml" "$CFG/secrets/.sops.yaml"
    echo "secret_key: secret-value" > "$CFG/secrets/plaintext.yaml"
    run "${C[@]}" secret encrypt "$CFG/secrets/plaintext.yaml"
    if assert_ok; then
        pass_test "SEC03"
    else fail_test "SEC03"; fi

    begin_test "SEC04: secret decrypt"
    if [ -f "$CFG/secrets/plaintext.yaml" ]; then
        run "${C[@]}" secret decrypt "$CFG/secrets/plaintext.yaml"
        if assert_ok; then
            pass_test "SEC04"
        else fail_test "SEC04"; fi
    else
        skip_test "SEC04" "No encrypted file from SEC03"
    fi

    unset SOPS_AGE_KEY_FILE
else
    skip_test "SEC03" "age-keygen or sops not available"
    skip_test "SEC04" "age-keygen or sops not available"
fi

begin_test "SEC05: secret edit (EDITOR=true)"
if [ -f "$CFG/secrets/plaintext.yaml" ]; then
    EDITOR=true run "${C[@]}" secret edit "$CFG/secrets/plaintext.yaml"
    if assert_ok; then
        pass_test "SEC05"
    else fail_test "SEC05"; fi
else
    skip_test "SEC05" "No encrypted file"
fi

# --- Secret backend detection tests (SEC06-SEC10) ---

# A backend whose CLI is missing gets one of two rows, and the host decides
# which. Where a manager packages the CLI, cfgd plans the install and the row
# names the backend that asked for it. Where no manager does, cfgd can install
# nothing, so it writes the skip row naming the provider and the missing tool.
# op, bw and vault are packaged only by brew, winget, chocolatey and scoop, so
# a Linux host with none of them is always in the second branch, and a
# developer box carrying linuxbrew is in the first. assert_missing_secret_cli
# asks which branch the host is in and assigns the matching expectation.
begin_test "SEC06: 1Password backend, op not installed"
if command -v op > /dev/null 2>&1; then
    skip_test "SEC06" "op CLI is installed, cannot test missing provider"
else
    SEC06_CFG="$SCRATCH/sec06/cfg"
    SEC06_TGT="$SCRATCH/sec06/home"
    SEC06_STATE="$SCRATCH/sec06/state"
    mkdir -p "$SEC06_CFG/profiles" "$SEC06_TGT" "$SEC06_STATE"
    cat > "$SEC06_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec06
spec:
  profile: sec06-profile
YAML
    cat > "$SEC06_CFG/profiles/sec06-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec06-profile
spec:
  secrets:
    - source: "1password://vault/item/field"
      target: $SEC06_TGT/test-secret
YAML
    run --config "$SEC06_CFG/cfgd.yaml" --state-dir "$SEC06_STATE" --no-color apply --dry-run
    if assert_ok && assert_contains "$OUTPUT" "1password" && assert_missing_secret_cli "$OUTPUT" "1password" "op"; then
        pass_test "SEC06"
    else fail_test "SEC06"; fi
fi

begin_test "SEC07: Bitwarden backend, bw not installed"
if command -v bw > /dev/null 2>&1; then
    skip_test "SEC07" "bw CLI is installed, cannot test missing provider"
else
    SEC07_CFG="$SCRATCH/sec07/cfg"
    SEC07_TGT="$SCRATCH/sec07/home"
    SEC07_STATE="$SCRATCH/sec07/state"
    mkdir -p "$SEC07_CFG/profiles" "$SEC07_TGT" "$SEC07_STATE"
    cat > "$SEC07_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec07
spec:
  profile: sec07-profile
YAML
    cat > "$SEC07_CFG/profiles/sec07-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec07-profile
spec:
  secrets:
    - source: "bitwarden://folder/item"
      target: $SEC07_TGT/test-secret
YAML
    run --config "$SEC07_CFG/cfgd.yaml" --state-dir "$SEC07_STATE" --no-color apply --dry-run
    if assert_ok && assert_contains "$OUTPUT" "bitwarden" && assert_missing_secret_cli "$OUTPUT" "bitwarden" "bw"; then
        pass_test "SEC07"
    else fail_test "SEC07"; fi
fi

begin_test "SEC08: Vault backend, vault not installed"
if command -v vault > /dev/null 2>&1; then
    skip_test "SEC08" "vault CLI is installed, cannot test missing provider"
else
    SEC08_CFG="$SCRATCH/sec08/cfg"
    SEC08_TGT="$SCRATCH/sec08/home"
    SEC08_STATE="$SCRATCH/sec08/state"
    mkdir -p "$SEC08_CFG/profiles" "$SEC08_TGT" "$SEC08_STATE"
    cat > "$SEC08_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec08
spec:
  profile: sec08-profile
YAML
    cat > "$SEC08_CFG/profiles/sec08-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec08-profile
spec:
  secrets:
    - source: "vault://secret/path#field"
      target: $SEC08_TGT/test-secret
YAML
    run --config "$SEC08_CFG/cfgd.yaml" --state-dir "$SEC08_STATE" --no-color apply --dry-run
    if assert_ok && assert_contains "$OUTPUT" "vault" && assert_missing_secret_cli "$OUTPUT" "vault" "vault"; then
        pass_test "SEC08"
    else fail_test "SEC08"; fi
fi

begin_test "SEC09: Unknown backend name"
SEC09_CFG="$SCRATCH/sec09/cfg"
SEC09_TGT="$SCRATCH/sec09/home"
SEC09_STATE="$SCRATCH/sec09/state"
mkdir -p "$SEC09_CFG/profiles" "$SEC09_TGT" "$SEC09_STATE"
cat > "$SEC09_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec09
spec:
  profile: sec09-profile
YAML
cat > "$SEC09_CFG/profiles/sec09-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec09-profile
spec:
  secrets:
    - source: "nonexistent-provider://some/ref"
      target: $SEC09_TGT/test-secret
YAML
# Unknown provider scheme is not recognized by parse_secret_reference, so the
# reconciler treats it as a SOPS file path. Apply may exit 0 but with error output,
# or exit non-zero. Either way, the output should mention the failed decrypt.
run --config "$SEC09_CFG/cfgd.yaml" --state-dir "$SEC09_STATE" --no-color apply --dry-run
if grep -qiE "sops|decrypt|failed|error|non.existent|cannot operate" <<<"$OUTPUT"; then
    pass_test "SEC09"
elif assert_fail; then
    pass_test "SEC09"
else fail_test "SEC09" "expected error output for unknown provider scheme"; fi

begin_test "SEC10: 1Password full flow via mock op binary"
SEC10_CFG="$SCRATCH/sec10/cfg"
SEC10_TGT="$SCRATCH/sec10/home"
SEC10_STATE="$SCRATCH/sec10/state"
# The e2e binary is a release build, which ignores CFGD_OP_BIN, so the mock
# reaches it as the `op` first on PATH.
SEC10_BIN="$SCRATCH/sec10/bin"
SEC10_MOCK="$SEC10_BIN/op"
mkdir -p "$SEC10_CFG/profiles" "$SEC10_TGT" "$SEC10_STATE" "$SEC10_BIN"

cat > "$SEC10_MOCK" << 'SCRIPT'
#!/bin/sh
# Mock op CLI: validates args and returns a known secret
if [ "$1" = "read" ] && [ "$2" = "--" ]; then
    ref="$3"
    case "$ref" in
        op://TestVault/GitHubToken/credential)
            printf 'ghp_mock1234567890abcdef'
            exit 0
            ;;
        op://TestVault/Missing/field)
            printf 'could not find item "Missing" in vault "TestVault"' >&2
            exit 1
            ;;
        *)
            printf 'unknown item reference: %s' "$ref" >&2
            exit 1
            ;;
    esac
fi
printf 'unexpected invocation: %s' "$*" >&2
exit 2
SCRIPT
chmod +x "$SEC10_MOCK"

cat > "$SEC10_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec10
spec:
  profile: sec10-profile
YAML
cat > "$SEC10_CFG/profiles/sec10-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec10-profile
spec:
  secrets:
    - source: "1password://TestVault/GitHubToken/credential"
      target: $SEC10_TGT/github-token
YAML

SAVED_PATH="$PATH"
export PATH="$SEC10_BIN:$PATH"
run --config "$SEC10_CFG/cfgd.yaml" --state-dir "$SEC10_STATE" --no-color apply --yes
export PATH="$SAVED_PATH"

if assert_ok && [ -f "$SEC10_TGT/github-token" ]; then
    CONTENT=$(cat "$SEC10_TGT/github-token")
    if [ "$CONTENT" = "ghp_mock1234567890abcdef" ]; then
        pass_test "SEC10"
    else
        fail_test "SEC10" "secret file content mismatch: got '$CONTENT'"
    fi
else
    fail_test "SEC10" "apply failed or target file not created"
fi

begin_test "SEC11: 1Password provider error propagation via mock"
SEC11_CFG="$SCRATCH/sec11/cfg"
SEC11_TGT="$SCRATCH/sec11/home"
SEC11_STATE="$SCRATCH/sec11/state"
mkdir -p "$SEC11_CFG/profiles" "$SEC11_TGT" "$SEC11_STATE"

cat > "$SEC11_CFG/cfgd.yaml" << 'YAML'
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: sec11
spec:
  profile: sec11-profile
YAML
cat > "$SEC11_CFG/profiles/sec11-profile.yaml" << YAML
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sec11-profile
spec:
  secrets:
    - source: "1password://TestVault/Missing/field"
      target: $SEC11_TGT/should-not-exist
YAML

SAVED_PATH="$PATH"
export PATH="$SEC10_BIN:$PATH"
run --config "$SEC11_CFG/cfgd.yaml" --state-dir "$SEC11_STATE" --no-color apply --yes
export PATH="$SAVED_PATH"

if assert_fail && assert_contains "$OUTPUT" "could not find item" && [ ! -f "$SEC11_TGT/should-not-exist" ]; then
    pass_test "SEC11"
else
    fail_test "SEC11" "expected the apply to fail naming the missing item, with no target file"
fi

print_summary "Secret"
