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
