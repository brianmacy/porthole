# Shared names and steps for these scripts. They source this file and use what it sets.
# shellcheck shell=bash disable=SC2034
APP_NAME="Porthole Host"
VIEWER_NAME=Porthole
AGENT_ID=io.github.brianmacy.remote-desktop-agent
DAEMON_ID=io.github.brianmacy.rdd
SSH_ID=io.github.brianmacy.rd-ssh
ROOT=/Library/RemoteDesktop
AGENT_LOG=$ROOT/log/agent.log
AGENT_PLIST=/Library/LaunchAgents/$AGENT_ID.plist
DAEMON_PLIST=/Library/LaunchDaemons/$DAEMON_ID.plist
SSH_PLIST=/Library/LaunchDaemons/$SSH_ID.plist
# Runs as root, so nobody else may be able to replace it.
SSH_HELPER=/Library/PrivilegedHelperTools/$SSH_ID
# macOS's own settings against restarting from the login page and from the Apple menu.
LOGIN_SETTINGS=/Library/Preferences/com.apple.loginwindow
NO_RESTART=({RestartDisabled,ShutDownDisabled}{,WhileLoggedIn} SleepDisabled)

# User ids of everybody who is logged in on the Mac, whether on its screen or not.
logged_in() { ps -axo uid=,comm= | awk '$2 ~ /\/loginwindow$/ && $1 != 0 { print $1 }' | sort -u; }

is_loaded() { launchctl print "$1" &>/dev/null; }

stop_all() {
    local service
    for service in "system/$DAEMON_ID" "system/$SSH_ID" $(logged_in | sed "s|.*|gui/&/$AGENT_ID|"); do
        if is_loaded "$service"; then
            launchctl bootout "$service"
            # It goes on in the background, and starting again before the end fails.
            while is_loaded "$service"; do sleep 0.2; done
        fi
    done
}

# Nothing can be done with the log but add to it, until this.
unlock_log() { if [[ -e $AGENT_LOG ]]; then chflags nouappnd "$AGENT_LOG"; fi; }

allow_restarts() {
    local setting
    for setting in "${NO_RESTART[@]}"; do
        if defaults read "$LOGIN_SETTINGS" "$setting" &>/dev/null; then
            defaults delete "$LOGIN_SETTINGS" "$setting"
        fi
    done
}

block_restarts() {
    local setting
    for setting in "${NO_RESTART[@]}"; do
        defaults write "$LOGIN_SETTINGS" "$setting" -bool true
    done
}

# Keeps the keys and the settings.
turn_off() {
    stop_all
    rm -f "${AGENT_PLIST:?}" "${DAEMON_PLIST:?}" "${SSH_PLIST:?}" "${SSH_HELPER:?}"
    allow_restarts
}

# The login page starts agents only when it appears itself. Nobody is logged in there, so nothing is lost.
restart_login_page() {
    if [[ $(stat -f %u /dev/console) == 0 ]]; then
        pkill -u 0 -x loginwindow || echo "the login page was not running"
    fi
}
