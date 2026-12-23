//! `rd-agent`, the part of the host that runs at the login page and in each user's login session.

fn main() -> anyhow::Result<()> {
    rd_agent::main()
}
