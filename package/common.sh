# Shared names and steps for these scripts.
APP_NAME=RemoteDesktopAgent
VIEWER_NAME=Porthole
AGENT_ID=io.github.brianmacy.remote-desktop-agent
DAEMON_ID=io.github.brianmacy.rdd
SSH_ID=io.github.brianmacy.rd-ssh
ROOT=/Library/RemoteDesktop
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

stop_all() {
    local service
    for service in "system/$DAEMON_ID" "system/$SSH_ID" $(logged_in | sed "s|.*|gui/&/$AGENT_ID|"); do
        if launchctl print "$service" &>/dev/null; then
            launchctl bootout "$service"
            # It goes on in the background, and starting again before the end fails.
            while launchctl print "$service" &>/dev/null; do sleep 0.2; done
        fi
    done
}

# The login page starts agents only when it appears itself. Nobody is logged in there, so nothing is lost.
restart_login_page() {
    if [[ $(stat -f %u /dev/console) == 0 ]]; then
        pkill -u 0 -x loginwindow || echo "the login page was not running"
    fi
}
