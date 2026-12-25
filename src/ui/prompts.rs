//! Asking the user to sign in, or whether to trust a server. The question comes from the
//! thread that runs `svn`, which waits for the answer; nothing else on the screen changes.

use std::{
    collections::VecDeque,
    future::poll_fn,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    task::{Poll, Waker},
    time::Duration,
};

use nsh_base::{checkbox, dialog, input};
use nsh_core::{
    ModalAnimation, SubmitBehavior,
    element::{ElementRef, Owner, Stored},
    prelude::*,
};

use super::{
    Client, State, action, caption,
    commit::{note, tick_box},
    in_background, palette,
};
use crate::{
    svn::{
        Ask, Before, Cancel, CertificateProblem, CertificateQuestion, Question, Reply, Secret,
        SignInQuestion, SvnError, UpdateProblem, Why,
    },
    when::Moment,
};

/// How often a waiting thread looks whether its request was cancelled.
const TICK: Duration = Duration::from_millis(100);
/// How many of a certificate's hosts are named before the rest is counted.
const NAMED: usize = 6;

/// A question on its way to the screen.
struct Asked {
    id: u64,
    question: Question,
    answer: mpsc::Sender<Reply>,
}

enum News {
    Asked(Box<Asked>),
    /// Nobody waits for this answer any more.
    Gone(u64),
}

/// Between the threads that ask and the screen.
#[derive(Default)]
struct Mailbox(Mutex<Mail>);

#[derive(Default)]
struct Mail {
    news: VecDeque<News>,
    last: u64,
    waker: Option<Waker>,
    /// The screen is gone, so nobody will answer.
    closed: bool,
}

impl Mailbox {
    fn mail(&self) -> MutexGuard<'_, Mail> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, news: News) {
        let mut mail = self.mail();
        mail.news.push_back(news);
        if let Some(waker) = mail.waker.take() {
            waker.wake();
        }
    }

    async fn next(&self) -> News {
        poll_fn(|context| {
            let mut mail = self.mail();
            match mail.news.pop_front() {
                Some(news) => Poll::Ready(news),
                None => {
                    mail.waker = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

impl Ask for Mailbox {
    fn ask(&self, question: Question, cancel: &Cancel) -> Reply {
        let (answer, answered) = mpsc::channel();
        let id = {
            let mut mail = self.mail();
            mail.last += 1;
            mail.last
        };
        self.post(News::Asked(Box::new(Asked {
            id,
            question,
            answer,
        })));
        loop {
            match answered.recv_timeout(TICK) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Reply::Cancel,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if cancel.is_cancelled() || self.mail().closed {
                self.post(News::Gone(id));
                return Reply::Cancel;
            }
        }
    }
}

/// Lets the threads go when the screen does.
struct CloseOnDrop(Arc<Mailbox>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let mut mail = self.0.mail();
        mail.closed = true;
        mail.news.clear();
    }
}

/// The question that shows. Every part is a handle, as in [`State`].
#[derive(Clone, Copy)]
pub struct Prompts {
    current: Signal<Option<Shown>>,
    mailbox: Stored<Arc<Mailbox>>,
    /// The app's owner: a new sign-in outlives the button that asked for it.
    owner: Stored<Owner>,
}

#[derive(Clone)]
struct Shown(Rc<Asked>);

impl PartialEq for Shown {
    fn eq(&self, other: &Shown) -> bool {
        self.0.id == other.0.id
    }
}

impl Prompts {
    pub fn new() -> Prompts {
        let mailbox = Arc::new(Mailbox::default());
        let current = signal(None::<Shown>);
        let close = CloseOnDrop(mailbox.clone());
        spawn(async move {
            loop {
                match close.0.next().await {
                    News::Asked(asked) => current.set(Some(Shown(Rc::from(asked)))),
                    News::Gone(id) => current.update(|current| {
                        current.take_if(|shown| shown.0.id == id);
                    }),
                }
            }
        });
        Prompts {
            current,
            mailbox: stored(mailbox),
            owner: stored(Owner::current()),
        }
    }

    /// What lets `svn` ask here.
    pub fn asker(self) -> Arc<dyn Ask> {
        self.mailbox.with(|mailbox| mailbox.clone())
    }

    fn answer(self, reply: Reply) {
        if let Some(shown) = self.current.get_untracked() {
            let _ = shown.0.answer.send(reply);
            self.current.set(None);
        }
    }
}

impl State {
    /// Asks for another sign-in, and does `then` if there is one.
    pub fn sign_in_as(self, then: impl Fn() + 'static) {
        let found = untracked(|| (self.client.get(), self.folder.get()));
        let (Some(client), Some(root)): (Option<Client>, Option<PathBuf>) = found else {
            return;
        };
        let owner = self.prompts.owner.with(|owner| *owner);
        owner.run(|| {
            spawn(async move {
                let asked =
                    in_background::<_, SvnError>(move |cancel| client.sign_in(&root, cancel));
                match asked.await {
                    Ok(true) => then(),
                    Ok(false) => {}
                    Err(error) => log::warn!("could not ask for a sign-in: {error}"),
                }
            })
        });
    }
}

/// The button that helps when the server knows the user, who may not do this.
pub fn other_sign_in(
    state: State,
    problem: UpdateProblem,
    then: impl Fn() + Clone + 'static,
) -> Option<impl IntoElement> {
    (problem == UpdateProblem::Forbidden).then(|| sign_in_button(state, then))
}

pub fn sign_in_button(state: State, then: impl Fn() + Clone + 'static) -> impl IntoElement {
    action("Sign in as someone else", false, move || {
        state.sign_in_as(then.clone());
    })
    .disabled(move || state.busy())
    .test_id("other-sign-in")
}

/// What lies over everything else while there is a question.
pub fn layer(state: State) -> impl IntoElement {
    let prompts = state.prompts;
    dynamic(move || {
        let Some(shown) = prompts.current.get() else {
            return view().into_element();
        };
        untracked(|| match &shown.0.question {
            Question::SignIn(question) => sign_in(prompts, question),
            Question::Certificate(question) => certificate(prompts, question),
        })
    })
}

/// A window in the window: what it says, which scrolls when there is little room, and
/// its buttons, which always show.
pub fn frame(
    on_cancel: impl Fn() + 'static,
    title: impl Into<SharedString>,
    width: f32,
    body: View,
    buttons: View,
) -> AnyElement {
    window(on_cancel, title.into(), width, body, buttons, None)
}

/// [`frame`] in which `first` gets the focus, wherever it is. It is the button that does
/// no harm.
pub fn asking(
    first: ElementRef,
    on_cancel: impl Fn() + 'static,
    title: impl Into<SharedString>,
    width: f32,
    body: View,
    buttons: View,
) -> AnyElement {
    window(on_cancel, title.into(), width, body, buttons, Some(first))
}

fn window(
    on_cancel: impl Fn() + 'static,
    title: SharedString,
    width: f32,
    body: View,
    buttons: View,
    first: Option<ElementRef>,
) -> AnyElement {
    let is_new = stored(true);
    dialog()
        .label(title.clone())
        .animation(ModalAnimation::Fade)
        .auto_focus(first.is_none())
        .on_cancel(on_cancel)
        .child(
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .p_4()
                .bg(palette::shade())
                .child(
                    view()
                        .test_id("prompt")
                        .on_layout(move |_: &Bounds<Points>| {
                            if let Some(first) = first
                                && is_new.replace(false)
                            {
                                first.focus();
                            }
                        })
                        .w(px(width))
                        .max_h_full()
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(palette::border())
                        .bg(palette::background())
                        .text_color(palette::foreground())
                        .shadow_lg()
                        .child(
                            scroll().flex_shrink(1.0).child(
                                view()
                                    .p_5()
                                    .gap_3()
                                    .child(text(title).text_lg().font_weight(FontWeight::SEMIBOLD))
                                    .child(body.gap_3()),
                            ),
                        )
                        .child(
                            buttons
                                .flex_row()
                                .justify_end()
                                .gap_2()
                                .px_5()
                                .py_4()
                                .border_t_1()
                                .border_color(palette::border()),
                        ),
                ),
        )
        .into_element()
}

/// Words that have to be read before the answer.
fn warning(content: impl Into<SharedString>) -> impl IntoElement {
    view()
        .p_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::deleted())
        .child(
            text(content.into())
                .test_id("prompt-warning")
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::deleted()),
        )
}

fn sign_in(prompts: Prompts, question: &SignInQuestion) -> AnyElement {
    let user = signal(question.user.clone());
    let password = stored(Secret::new(String::new()));
    let has_password = signal(false);
    let can_remember = question.can_remember;
    let remember = signal(question.remember && can_remember);
    let user_box = element_ref();
    let password_box = element_ref();

    let ready = computed(move || has_password.get() && user.with(|user| !user.is_empty()));
    let submit = move || {
        if ready.get_untracked() {
            // It leaves nothing behind here.
            let password = password.replace(Secret::new(String::new()));
            prompts.answer(Reply::SignIn {
                user: user.get_untracked(),
                password,
                remember: remember.get_untracked(),
            });
        } else if user.with_untracked(String::is_empty) {
            user_box.focus();
        } else {
            password_box.focus();
        }
    };

    let why = match question.why {
        Why::Needed | Why::Other => None,
        Why::Wrong => Some("The server didn't accept this user name and password. Try again."),
        Why::SavedWrong => Some("The server no longer accepts the password that was saved."),
        Why::Name => Some(
            "svn can't read this user name with your Windows language settings. Use another one, or turn on \"Use Unicode UTF-8 for worldwide language support\" in Windows.",
        ),
    };
    let to_user = question.user.is_empty() || matches!(question.why, Why::Name | Why::Other);
    let realm = question.realm.clone();
    let body = view()
        .child(
            view()
                .gap_1()
                .child(
                    text(question.server.clone())
                        .test_id("prompt-server")
                        .selectable(true)
                        .text_sm(),
                )
                .children(realm.map(|realm| {
                    caption(format!("Realm: {realm}"))
                        .test_id("prompt-realm")
                        .text_xs()
                })),
        )
        .children(why.map(warning))
        .child(field(
            "User name",
            "sign-in-user",
            user_box,
            text_box()
                .default_value(question.user.clone())
                .auto_focus(to_user)
                .select_text_on_focus(true)
                .on_change(move |text: &str| user.set(text.to_owned()))
                .on_submit(move |_: &str| submit()),
        ))
        .child(field(
            "Password",
            "sign-in-password",
            password_box,
            text_box()
                .masked(true)
                .auto_focus(!to_user)
                .on_change(move |text: &str| {
                    // The one before is overwritten when it goes.
                    password.replace(Secret::new(text.to_owned()));
                    has_password.set(!text.is_empty());
                })
                .on_submit(move |_: &str| submit()),
        ))
        .children(can_remember.then(|| {
            checkbox()
                .checked(remember)
                .on_change(move |on: &bool| remember.set(*on))
                .accessibility_label("Remember me")
                .test_id("remember")
                .rounded(px(4.0))
                .border_1()
                .border_color(palette::background())
                .focus_visible(|s| s.border_color(palette::accent()))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(tick_box(move || remember.get(), || false))
                        .child(text("Remember me").text_sm()),
                )
        }))
        .child(
            note(
                move || {
                    match (can_remember, remember.get()) {
                        (true, true) => {
                            "Subversion saves the password, encrypted by Windows. Other Subversion programs use it too."
                        }
                        (true, false) => "You stay signed in until Ultra SVN closes.",
                        (false, _) => {
                            "Your Subversion settings don't let passwords be saved, so you stay signed in until Ultra SVN closes."
                        }
                    }
                    .to_owned()
                },
                palette::muted(),
            )
            .test_id("remember-note"),
        );
    let buttons = view()
        .child(
            action("Cancel", false, move || prompts.answer(Reply::Cancel)).test_id("prompt-cancel"),
        )
        .child(
            action("Sign in", true, submit)
                .disabled(move || !ready.get())
                .test_id("sign-in"),
        );
    let cancel = move || prompts.answer(Reply::Cancel);
    frame(cancel, "Sign in", 420.0, body, buttons)
}

fn text_box() -> Input {
    input()
        .auto_correct(false)
        // The dialog closes by itself, or the text has to be corrected.
        .submit_behavior(SubmitBehavior::Submit)
        .text_sm()
        .text_color(palette::foreground())
        .px_3()
        .py_2()
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::control())
        .focus(|s| s.border_color(palette::accent()))
        .bg(palette::background())
}

fn field(
    label: &'static str,
    id: &'static str,
    place: ElementRef,
    content: Input,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
        .child(content.label(label).test_id(id).element_ref(&place))
}

/// A date of a certificate, on the clock of this computer.
fn date(date: &str) -> String {
    Moment::parse(date).map_or_else(|| date.to_owned(), Moment::long)
}

fn hosts(names: &[String]) -> String {
    let named = names.iter().take(NAMED).cloned().collect::<Vec<_>>();
    match names.len().saturating_sub(NAMED) {
        0 => named.join(", "),
        more => format!("{} and {more} more", named.join(", ")),
    }
}

/// `a1b2…` as `A1:B2:…`, which is how it is compared.
fn fingerprint(digits: &str) -> String {
    let digits = digits.to_ascii_uppercase();
    let pairs = digits.as_bytes().chunks(2);
    pairs
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>()
        .join(":")
}

/// What is wrong, in plain words.
fn describe(problem: CertificateProblem, question: &CertificateQuestion) -> String {
    let certificate = &question.certificate;
    match problem {
        CertificateProblem::NotYetValid => {
            format!("It is not valid before {}.", date(&certificate.from))
        }
        CertificateProblem::Expired => format!("It expired on {}.", date(&certificate.until)),
        CertificateProblem::OtherHost if certificate.hosts.is_empty() => {
            "It is not for this server's name.".to_owned()
        }
        CertificateProblem::OtherHost => {
            format!(
                "It is for {}, not for this server's name.",
                hosts(&certificate.hosts)
            )
        }
        CertificateProblem::UnknownIssuer => {
            "Subversion doesn't know who issued it. Anyone can make a certificate like this."
                .to_owned()
        }
    }
}

fn certificate(prompts: Prompts, question: &CertificateQuestion) -> AnyElement {
    let found = &question.certificate;
    let before = match question.before {
        Before::Nothing => None,
        Before::Another => Some(
            "This is not the certificate you trusted for this server before. Someone may be pretending to be the server. Ask whoever runs it whether the certificate was replaced, and compare the fingerprint, before you trust it.",
        ),
        Before::FewerProblems => {
            Some("You trusted this certificate before, but there is a new problem with it now.")
        }
    };
    let names = Some(hosts(&found.hosts)).filter(|hosts| !hosts.is_empty());
    let rows = [
        ("Issued to", Some(found.subject.clone())),
        ("For", names),
        ("Issued by", Some(found.issuer.clone())),
        ("Valid from", Some(date(&found.from))),
        ("Valid until", Some(date(&found.until))),
    ];
    let rows = rows
        .into_iter()
        .filter_map(|(name, value)| Some(row(name, value?, false).into_element()))
        .chain([
            row("SHA-256", fingerprint(&found.sha256), true).into_element(),
            row("SHA-1", fingerprint(&found.sha1), true).into_element(),
        ]);
    let problems = question.problems.iter().map(|problem| {
        view()
            .flex_row()
            .gap_2()
            .child(text("•").text_sm().text_color(palette::deleted()))
            .child(
                text(describe(*problem, question))
                    .flex_1()
                    .text_sm()
                    .text_color(palette::deleted()),
            )
            .into_element()
    });
    let kept = match (question.can_trust_once, question.can_trust_always) {
        (true, true) => {
            "\"Trust once\" lasts until Ultra SVN closes. \"Always trust\" is saved for every Subversion program. Both are only for this certificate, with these problems."
        }
        (true, false) => {
            "Your Subversion settings don't let certificates be saved, so trusting it lasts until Ultra SVN closes."
        }
        (false, true) => {
            "With the Subversion settings of this computer, Ultra SVN can only trust it for good."
        }
        (false, false) => "Your Subversion settings don't let Ultra SVN trust it.",
    };
    let body = view()
        .child(
            text(format!(
                "Ultra SVN can't verify that this is really {}.",
                question.server
            ))
            .test_id("prompt-server")
            .text_sm(),
        )
        .children(before.map(warning))
        .child(view().gap_1().test_id("prompt-problems").children(problems))
        .child(
            view()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .bg(palette::panel())
                .children(rows),
        )
        .child(caption(kept).text_xs());
    let trust = move |always| move || prompts.answer(Reply::Trust { always });
    let buttons = view()
        .child(
            // The first one, so Enter does no harm.
            action("Cancel", true, move || prompts.answer(Reply::Cancel)).test_id("prompt-cancel"),
        )
        .children(
            question
                .can_trust_once
                .then(|| action("Trust once", false, trust(false)).test_id("trust-once")),
        )
        .children(
            question
                .can_trust_always
                .then(|| action("Always trust", false, trust(true)).test_id("trust-always")),
        );
    let title = if question.before == Before::Another {
        "The server's certificate changed"
    } else {
        "Do you trust this server?"
    };
    let cancel = move || prompts.answer(Reply::Cancel);
    frame(cancel, title, 560.0, body, buttons)
}

fn row(name: &'static str, value: String, is_code: bool) -> impl IntoElement {
    let value = text(value).flex_1().selectable(true).text_xs();
    view()
        .flex_row()
        .gap_3()
        .child(
            text(name)
                .w(px(80.0))
                .text_xs()
                .text_color(palette::muted()),
        )
        .child(if is_code {
            value.font_family("Consolas, monospace")
        } else {
            value
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_are_put_in_plain_words() {
        assert_eq!(fingerprint("0a1bff"), "0A:1B:FF");
        let names: Vec<String> = (0..8).map(|at| format!("h{at}")).collect();
        assert_eq!(hosts(&names[..2]), "h0, h1");
        assert!(hosts(&names).ends_with("h5 and 2 more"));
        assert_eq!(date("soon"), "soon");
    }

    #[test]
    fn a_thread_is_let_go_when_nobody_will_answer() {
        let question = || {
            Question::SignIn(SignInQuestion {
                server: String::new(),
                realm: None,
                user: String::new(),
                why: Why::Needed,
                remember: false,
                can_remember: false,
            })
        };
        let mailbox = Arc::new(Mailbox::default());
        let cancel = Cancel::default();
        cancel.cancel();
        assert!(matches!(mailbox.ask(question(), &cancel), Reply::Cancel));
        drop(CloseOnDrop(mailbox.clone()));
        let reply = mailbox.ask(question(), &Cancel::default());
        assert!(matches!(reply, Reply::Cancel));
    }
}
