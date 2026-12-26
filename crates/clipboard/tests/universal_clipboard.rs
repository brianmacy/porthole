//! Apple's Universal Clipboard brings what was copied on the other Mac too, a moment after us. Whoever asks macOS what it is
//! waits for the other Mac, and then nobody can use the clipboard for up to 10 s. Runs with macOS's own clipboard service inside
//! this program, and a pretended other device.

mod watchdog;

use std::{
    process,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clipboard::{Clipboard, Connection, KNOWN, POLL};
use dispatch2::run_on_main;
use mac_sys::{
    app,
    clipboard::{
        Clipboard as Board,
        pretend::{Reply, UniversalClipboard, use_old_way},
    },
};
use proto::{Clipboard as Message, Contents, Secret};
use tokio::{
    sync::mpsc::UnboundedReceiver,
    task::{JoinHandle, spawn_blocking},
    time::{sleep, timeout},
};

use watchdog::part;

const PATIENCE: Duration = Duration::from_secs(5);
/// Long enough for something to happen that must not.
const QUIET: Duration = Duration::from_millis(500);
/// Our promise has to be back by then.
const LATEST: Duration = Duration::from_millis(500);
/// macOS has told every program of a change by then.
const SETTLED: Duration = Duration::from_millis(50);
/// Longer than a test takes.
const HANGS: Duration = Duration::from_secs(60);
/// The main thread must not stop for this long.
const STOPPED: Duration = Duration::from_millis(250);

/// macOS gives the clipboard to the main thread.
fn main() -> Result<()> {
    if !UniversalClipboard::is_checked_here() {
        println!("NOT TESTED: checked on macOS 27 only");
        return Ok(());
    }
    part("starting Apple's clipboard service in this program");
    let Some(apple) = UniversalClipboard::start()? else {
        println!("NOT TESTED: this macOS has no functions to pretend a Universal Clipboard");
        return Ok(());
    };
    part("starting the test");
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let result = runtime.block_on(run(apple));
        match &result {
            Ok(()) => println!("test result: ok"),
            Err(e) => eprintln!("{e:#}"),
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

async fn run(apple: UniversalClipboard) -> Result<()> {
    let why_not = Board::general().why_not().map(|why| format!("{why:#}"));
    // A supported way too, for a macOS that lacks what we need.
    use_old_way(true);
    let mut test = Test::new(apple).await?;
    part("the old way brings the promise back");
    test.the_old_way_brings_the_promise_back().await?;
    part("the old way keeps what the user copies");
    test.the_old_way_keeps_what_the_user_copies().await?;
    println!("the old way: ok");
    if let Some(why) = why_not {
        println!("THE QUICK WAY IS NOT TESTED, this macOS cannot do it: {why}");
        return Ok(());
    }
    use_old_way(false);
    let mut test = Test::new(test.apple).await?;
    for reply in [
        Reply::Fails(HANGS),
        Reply::Fails(Duration::ZERO),
        Reply::Text(Duration::from_secs(1)),
        Reply::Text(Duration::ZERO),
    ] {
        part("the promise is back at once");
        test.the_promise_is_back_at_once(reply).await?;
    }
    part("what the user copies wins");
    test.what_the_user_copies_wins().await?;
    part("something from elsewhere stays");
    test.something_from_elsewhere_stays().await?;
    part("the other side gets only what was offered");
    test.the_other_side_gets_only_what_was_offered().await?;
    // The last, as nothing about the clipboard works while it hangs.
    part("nothing on the main thread waits");
    test.nothing_on_the_main_thread_waits().await
}

struct Test {
    apple: UniversalClipboard,
    board: Arc<Board>,
    connection: Connection,
    messages: UnboundedReceiver<Message>,
    /// The other side's numbers.
    offers: u64,
}

impl Test {
    async fn new(apple: UniversalClipboard) -> Result<Self> {
        let clipboard = Clipboard::new(Board::general(), true);
        let (connection, messages, _) = clipboard.connect();
        connection.open(false);
        connection.settled().await;
        Ok(Self {
            apple,
            board: Arc::new(Board::general()),
            connection,
            messages,
            offers: 0,
        })
    }

    /// The other side offers text.
    async fn offer(&mut self) -> Result<i64> {
        self.offers += 1;
        let before = self.board.number()?;
        let offer = Message::Offer {
            number: self.offers,
            private: false,
            contents: Contents::TEXT,
        };
        self.connection.receive(offer);
        self.connection.settled().await;
        let after = self.board.number()?;
        ensure!(after != before, "nothing was promised");
        Ok(after)
    }

    /// The number once macOS has told this program of the last change, which takes a moment.
    async fn settled(&self) -> Result<i64> {
        sleep(SETTLED).await;
        self.board.number()
    }

    /// What an app gets that pastes now.
    async fn paste(&mut self) -> Result<String> {
        let board = self.board.clone();
        let app = spawn_blocking(move || board.text(board.number()?, true));
        let Message::Fetch { number } = next(&mut self.messages).await? else {
            bail!("nobody asked for the text");
        };
        ensure!(number == self.offers, "asked for another text");
        let text = Secret::new(format!("text {number}"));
        self.connection.receive(Message::Text { number, text });
        self.connection.settled().await;
        Ok(app.await???.to_string())
    }

    /// It asks what there is, and so waits for the other device's reply.
    async fn the_old_way_brings_the_promise_back(&mut self) -> Result<()> {
        for takes in [Duration::ZERO, Duration::from_secs(1)] {
            let ours = self.offer().await?;
            self.apple.announce(Reply::Text(takes));
            let started = Instant::now();
            // The next number is Universal Clipboard's, and the one after that ours again.
            while self.board.number()? < ours + 2 {
                let latest = KNOWN + takes + Duration::from_secs(1);
                ensure!(started.elapsed() < latest, "{takes:?}: not back in time");
                sleep(Duration::from_millis(10)).await;
            }
            println!("the old way: back after {:?}", started.elapsed());
            let pasted = self.paste().await?;
            ensure!(pasted == format!("text {}", self.offers), "other text");
            self.apple.withdraw();
            self.settled().await?;
        }
        Ok(())
    }

    async fn the_old_way_keeps_what_the_user_copies(&mut self) -> Result<()> {
        for announced in [false, true] {
            let ours = self.offer().await?;
            if announced {
                self.apple.announce(Reply::Text(Duration::ZERO));
                while self.board.number()? == ours {
                    sleep(Duration::from_millis(1)).await;
                }
            }
            self.board.copy("mine", false)?;
            let number = self.settled().await?;
            sleep(KNOWN + Duration::from_secs(1)).await;
            ensure!(self.board.number()? == number, "it was replaced");
            ensure!(self.board.text(number, false)??.as_str() == "mine");
            self.connection.look();
            self.connection.settled().await;
            self.offered(number).await?;
            self.apple.withdraw();
            self.settled().await?;
        }
        Ok(())
    }

    async fn the_promise_is_back_at_once(&mut self, reply: Reply) -> Result<()> {
        let mut worst = Duration::ZERO;
        for _ in 0..10 {
            let mut ours = self.offer().await?;
            let asked = self.apple.asked();
            // Later copies on the other Mac are announced too.
            for _ in 0..2 {
                self.apple.announce(reply);
                let started = Instant::now();
                // Until something new from this Mac is in front of it.
                while self.board.last_here(self.board.number()?, Some(ours), None) == Some(ours) {
                    ensure!(
                        started.elapsed() < LATEST,
                        "{reply:?}: not back in time, and we asked {} times what it is",
                        self.apple.asked() - asked
                    );
                    sleep(Duration::from_millis(1)).await;
                }
                worst = worst.max(started.elapsed());
                ours = self.settled().await?;
            }
            ensure!(self.apple.asked() == asked, "we asked what it is");
            let pasted = self.paste().await?;
            ensure!(pasted == format!("text {}", self.offers), "other text");
            // It stays when the other device's is gone.
            self.apple.withdraw();
            ensure!(self.settled().await? == ours, "it is gone");
        }
        println!("{reply:?}: back within {worst:?}");
        Ok(())
    }

    /// Also right after an offer, and while Universal Clipboard has something.
    async fn what_the_user_copies_wins(&mut self) -> Result<()> {
        for announced in [false, true] {
            let ours = self.offer().await?;
            if announced {
                self.apple.announce(Reply::Fails(HANGS));
                while self.board.last_here(self.board.number()?, Some(ours), None) == Some(ours) {
                    sleep(Duration::from_millis(1)).await;
                }
            }
            self.board.copy("mine", false)?;
            let number = self.board.number()?;
            sleep(QUIET).await;
            ensure!(self.board.number()? == number, "it was replaced");
            ensure!(self.board.text(number, false)??.as_str() == "mine");
            // It is offered once the user is in the window, as is what they copy next.
            self.connection.look();
            self.connection.settled().await;
            self.offered(number).await?;
            self.apple.withdraw();
        }
        // Even if Universal Clipboard brings something before we have seen the copy.
        for _ in 0..20 {
            self.offer().await?;
            let asked = self.apple.asked();
            self.board.copy("mine", false)?;
            let number = self.board.number()?;
            self.apple.announce(Reply::Fails(HANGS));
            sleep(Duration::from_millis(100)).await;
            ensure!(self.apple.asked() == asked, "we asked what it is");
            self.apple.withdraw();
            ensure!(self.settled().await? == number, "it was replaced");
            ensure!(self.board.text(number, false)??.as_str() == "mine");
        }
        Ok(())
    }

    async fn offered(&mut self, number: i64) -> Result<()> {
        let Message::Offer {
            number: offered, ..
        } = next(&mut self.messages).await?
        else {
            bail!("no offer");
        };
        ensure!(
            offered.cast_signed() == number,
            "something else was offered"
        );
        Ok(())
    }

    /// Such as from an iPhone, when the other side has offered nothing lately.
    async fn something_from_elsewhere_stays(&mut self) -> Result<()> {
        self.board.copy("mine", false)?;
        self.connection.look();
        self.connection.settled().await;
        self.offered(self.board.number()?).await?;
        let asked = self.apple.asked();
        for _ in 0..3 {
            self.apple.announce(Reply::Fails(HANGS));
            let number = self.settled().await?;
            for _ in 0..3 {
                self.connection.look();
                self.connection.settled().await;
                sleep(POLL).await;
            }
            ensure!(self.board.number()? == number, "it was replaced");
            ensure!(self.messages.try_recv().is_err(), "it was offered");
        }
        // What the user copies while that is there is offered.
        self.board.copy("newer", false)?;
        let number = self.settled().await?;
        self.connection.look();
        self.connection.settled().await;
        self.offered(number).await?;
        self.apple.withdraw();
        self.settled().await?;
        // Also if we have not seen what the user copied before that.
        self.board.copy("not seen", false)?;
        self.apple.announce(Reply::Fails(HANGS));
        self.settled().await?;
        self.connection.look();
        self.connection.settled().await;
        ensure!(self.messages.try_recv().is_err(), "it was offered");
        ensure!(self.apple.asked() == asked, "we asked what it is");
        // A program that has just started does not know what was there before.
        let clipboard = Clipboard::new(Board::general(), true);
        let (new, mut messages, _) = clipboard.connect();
        new.open(true);
        new.settled().await;
        new.look();
        new.settled().await;
        ensure!(messages.try_recv().is_err(), "it was offered");
        ensure!(self.apple.asked() == asked, "we asked what it is");
        self.apple.withdraw();
        Ok(())
    }

    /// Not what Universal Clipboard has brought since, and we do not ask what that is.
    async fn the_other_side_gets_only_what_was_offered(&mut self) -> Result<()> {
        for announcements in 1..3 {
            self.board.copy("mine", false)?;
            self.connection.look();
            self.connection.settled().await;
            let number = self.board.number()?;
            self.offered(number).await?;
            let asked = self.apple.asked();
            for _ in 0..announcements {
                self.apple.announce(Reply::Fails(HANGS));
                self.settled().await?;
                // As both sides do all the time.
                self.connection.poll(false);
                self.connection.settled().await;
            }
            let fetch = Message::Fetch {
                number: number.cast_unsigned(),
            };
            self.connection.receive(fetch);
            self.connection.settled().await;
            let Message::Text { text, .. } = next(&mut self.messages).await? else {
                bail!("no answer");
            };
            ensure!(text.expose().is_empty(), "something was given");
            ensure!(self.apple.asked() == asked, "we asked what it is");
            // Not withdrawn: macOS then tells no program of the next announcement.
        }
        self.apple.withdraw();
        Ok(())
    }

    /// If another app has asked before us, we cannot help it, but Porthole's windows go on.
    async fn nothing_on_the_main_thread_waits(&mut self) -> Result<()> {
        let hangs = Duration::from_secs(2);
        self.apple.announce(Reply::Fails(hangs));
        self.settled().await?;
        let app = self.another_app_asks().await?;
        let started = Instant::now();
        let offer = Message::Offer {
            number: self.offers + 1,
            private: false,
            contents: Contents::TEXT,
        };
        self.connection.receive(offer);
        self.connection.settled().await;
        self.connection.look();
        self.connection.settled().await;
        while !app.is_finished() {
            let asked = Instant::now();
            spawn_blocking(|| run_on_main(|_| ())).await?;
            ensure!(asked.elapsed() < STOPPED, "the main thread waits");
            // Nobody waits for this one. Handling it needs what an app that pastes needs too.
            let (number, text) = (u64::MAX, Secret::default());
            let message = Message::Text { number, text };
            self.connection.receive(message);
            ensure!(asked.elapsed() < STOPPED, "messages wait");
            sleep(Duration::from_millis(5)).await;
        }
        app.await?;
        ensure!(started.elapsed() > hangs / 2, "the test does not work");
        self.offers += 1;
        sleep(QUIET).await;
        let pasted = self.paste().await?;
        ensure!(pasted == format!("text {}", self.offers), "other text");

        // The connection can end meanwhile. The copy ends the promise, which would be back before the app asks, and AppKit asks
        // only if macOS has told it of the announcement.
        self.apple.withdraw();
        self.board.copy("mine", false)?;
        self.connection.look();
        self.connection.settled().await;
        self.apple.announce(Reply::Fails(hangs));
        self.settled().await?;
        let app = self.another_app_asks().await?;
        self.connection.look();
        self.connection.settled().await;
        let started = Instant::now();
        run_on_main(|_| self.connection.close());
        ensure!(started.elapsed() < STOPPED, "closing waits");
        ensure!(!app.is_finished(), "the test does not work");
        Ok(())
    }

    /// Returns once macOS has asked the other device.
    async fn another_app_asks(&self) -> Result<JoinHandle<()>> {
        let asked = self.apple.asked();
        let app = spawn_blocking(UniversalClipboard::ask);
        let waiting = async {
            while self.apple.asked() == asked {
                sleep(Duration::from_millis(1)).await;
            }
        };
        timeout(PATIENCE, waiting)
            .await
            .with_context(|| format!("nobody asked, number {:?}", self.board.number()))?;
        Ok(app)
    }
}

async fn next(messages: &mut UnboundedReceiver<Message>) -> Result<Message> {
    let message = timeout(PATIENCE, messages.recv())
        .await
        .context("no message")?;
    message.context("no more messages")
}
