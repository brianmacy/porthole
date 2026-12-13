# Shared names for the S7 scripts.
APP_NAME=S7Login
BINARY=s7-login
BUNDLE_ID=io.github.brianmacy.s7-login
ROOT=/Library/$APP_NAME
PLIST=/Library/LaunchAgents/$BUNDLE_ID.plist
LOCK_PLIST=/Library/LaunchAgents/$BUNDLE_ID.lock-test.plist
# Throwaway account the tests log in to and unlock.
TEST_USER=s7test
PASSWORD_FILE=$ROOT/test-password

# Whether macOS accepts $1 as the throwaway account's password. Each wrong one counts as a failed login.
password_works() {
    dscl . -authonly "$TEST_USER" "$1" &>/dev/null
}

# Sets PASSWORD to one that macOS accepts, or exits before anything is changed.
ask_password() {
    read -rsp "Password of the throwaway account $TEST_USER (not yours): " PASSWORD && echo
    [[ $PASSWORD =~ ^[a-z0-9]+$ ]] || { echo "use only a-z and 0-9; nothing changed" >&2; exit 1; }
    password_works "$PASSWORD" || { echo "macOS says that is not $TEST_USER's password; nothing changed" >&2; exit 1; }
}

# Only root and the throwaway account can read it, so the lock test cannot run in any other account.
save_password() {
    install -o "$TEST_USER" -m 400 /dev/null "$PASSWORD_FILE"
    printf '%s\n' "$PASSWORD" >"$PASSWORD_FILE"
}
