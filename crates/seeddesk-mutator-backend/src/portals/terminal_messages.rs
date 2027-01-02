//! The command-line mode a terminal agent writes to a chat it prepared with:
//! `--seeddesk-mutator-message-chat-cli`.
//!
//! A Codex CLI, Claude Code or Antigravity CLI conversation that prepared a
//! chat with `--seeddesk-mutator-prepare-chat-cli` often learns something
//! that chat needs afterwards. This mode lets that same conversation tell
//! it, through the durable path `message_chat` uses between chats: the
//! message waits in an inbox beside the chat, a window hands it to the chat's
//! host like a message from a linked chat, and the agent reads it labelled as
//! coming from the terminal agent that prepared the chat, never from the
//! person.
//!
//! Only the conversation that prepared the chat may write to it. The command
//! runs with the person's whole authority over the repository, so this is
//! no security boundary against them; it keeps one terminal's words out of
//! chats another terminal, another chat or the person started, where nobody
//! expects them. Every terminal agent that prepares a chat is that chat's
//! preparer, so the narrow rule costs the one real use nothing.

use super::*;
use crate::question_routing::{
    MessageDelivery, MessageOptions, TerminalCli, TerminalPreparer, MAX_CHAT_MESSAGE,
};

/// Interrupt the chat instead of leaving the message for its next turn.
const MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT: &str = "--interrupt";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalMessageOutcome {
    /// The chat was opened: its host takes the message the next time a
    /// Mutator window runs.
    Delivered,
    /// Nobody has opened the chat yet: the message waits and reaches the
    /// agent right after the opening.
    Held,
}

/// The terminal conversation this command runs in, found the way `--fork`
/// finds it, or none when it runs in a plain shell or the conversation's
/// identity is malformed. A preparation records it, and never fails over it.
pub(super) fn current_terminal_preparer() -> Option<TerminalPreparer> {
    let (cli, conversation) = current_terminal_conversation().ok().flatten()?;
    Some(TerminalPreparer::new(cli, &conversation))
}

fn current_terminal_conversation() -> Result<Option<(TerminalCli, String)>> {
    terminal_conversation_of(
        std::env::var_os("CODEX_THREAD_ID").as_deref(),
        std::env::var_os(CLAUDE_CODE_SESSION_ENV).as_deref(),
        std::env::var_os(crate::agents::gemini_fork::ANTIGRAVITY_CONVERSATION_ENV).as_deref(),
    )
}

/// Check Codex before Claude because Codex inherits Claude's env var when launched from a Claude
/// terminal.
fn terminal_conversation_of(
    codex: Option<&OsStr>,
    claude: Option<&OsStr>,
    gemini: Option<&OsStr>,
) -> Result<Option<(TerminalCli, String)>> {
    if codex.is_none() && claude.is_none() && gemini.is_none() {
        return Ok(None);
    }
    let text = |value: Option<&OsStr>, name: &str| -> Result<String> {
        value
            .and_then(OsStr::to_str)
            .map(str::to_owned)
            .with_context(|| format!("{name} is not UTF-8"))
    };
    Ok(Some(match terminal_provider(codex, claude, gemini)? {
        Backend::Codex => (TerminalCli::Codex, text(codex, "CODEX_THREAD_ID")?),
        Backend::Gemini => (
            TerminalCli::Antigravity,
            text(gemini, "ANTIGRAVITY_CONVERSATION_ID")?,
        ),
        _ => {
            let session = text(claude, CLAUDE_CODE_SESSION_ENV)?;
            ensure!(
                uuid::Uuid::parse_str(&session).is_ok(),
                "{CLAUDE_CODE_SESSION_ENV} does not name a Claude Code conversation"
            );
            (TerminalCli::ClaudeCode, session)
        }
    }))
}

pub(super) fn terminal_cli_of(backend: Backend) -> Result<TerminalCli> {
    Ok(match backend {
        Backend::Codex => TerminalCli::Codex,
        Backend::Claude => TerminalCli::ClaudeCode,
        Backend::Gemini => TerminalCli::Antigravity,
        Backend::Pi => anyhow::bail!("opening a Pi chat in a terminal is not supported yet"),
    })
}

pub(super) fn later_message_note(identity: &str, recorded: bool) -> String {
    if recorded {
        format!(
            "If this conversation later learns something the chat needs, write it to the chat \
             with `.git/seeddesk/{REPOSITORY_COMMAND_LINE_CLIENT_NAME} \
             {MESSAGE_CHAT_CLI_ARGUMENT} {identity} [{MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT}] < \
             message.txt` instead of asking the person to pass it on."
        )
    } else {
        "This command ran in no Codex CLI, Claude Code or Antigravity CLI conversation, so no \
         terminal can write to this chat later."
            .to_owned()
    }
}

pub fn run_message_chat_cli(arguments: &[String]) -> Result<()> {
    if arguments
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        print!("{}", message_chat_cli_usage());
        return Ok(());
    }
    if prepare_chat_cli_is_inside_chat(
        std::env::var_os(PREPARE_CHAT_SOCKET_ENV).as_deref(),
        std::env::var_os("SEEDDESK_MUTATOR_CHAT_ID").as_deref(),
    ) {
        bail!("{}", message_chat_cli_sandbox_refusal());
    }
    let (chat, options) = parse_message_chat_cli_arguments(arguments)?;
    let (cli, conversation) = current_terminal_conversation()?.with_context(|| {
        format!(
            "this command writes for the Codex CLI, Claude Code or Antigravity CLI \
             conversation that prepared the chat, and none runs here: CODEX_THREAD_ID, \
             ANTIGRAVITY_CONVERSATION_ID and {CLAUDE_CODE_SESSION_ENV} are all unset. Run it \
             inside that conversation"
        )
    })?;
    let directory = std::env::current_dir().context("read the working directory")?;
    let canonical_root = canonical_root_for_command_line_preparation(&directory)?;
    let text = read_terminal_message()?;
    let store = ChatStore::open(&canonical_root)?;
    let outcome = message_terminal_chat(&store, &chat, cli, &conversation, &text, &options)?;
    flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
    match outcome {
        TerminalMessageOutcome::Held => {
            println!("held");
            eprintln!(
                "Nobody has opened chat {chat} yet. The message waits beside it and reaches its \
                 agent right after its opening, when the person opens it. Holding it starts \
                 nothing."
            );
        }
        TerminalMessageOutcome::Delivered => {
            println!("delivered");
            eprintln!(
                "{} Read its answers with `python3 scripts/chat_transcript.py {chat}`; check \
                 `{CHAT_STATUS_COMMAND} {chat}` before you describe the chat's state.",
                if options.delivery == MessageDelivery::Interrupt {
                    "The message reaches the chat's agent as soon as a Mutator window runs, \
                     starting a turn if none runs."
                } else {
                    "The chat's agent reads the message at its next turn; it starts no turn and \
                     ends no wait. Use --interrupt when the chat must act on it now."
                }
            );
        }
    }
    Ok(())
}

fn parse_message_chat_cli_arguments(arguments: &[String]) -> Result<(String, MessageOptions)> {
    let mut chat = None;
    let mut options = MessageOptions {
        delivery: MessageDelivery::Informational,
        progress_key: None,
    };
    for argument in arguments {
        match argument.as_str() {
            MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT => options.delivery = MessageDelivery::Interrupt,
            identity if chat.is_none() && crate::is_chat_identity(identity) => {
                chat = Some(identity.to_owned());
            }
            _ => bail!(
                "unexpected argument {argument:?}: give the chat's 32-character identity and, \
                 optionally, {MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT}\n\n{}",
                message_chat_cli_usage()
            ),
        }
    }
    let chat = chat.with_context(|| {
        format!(
            "name the chat to write to by its 32-character identity\n\n{}",
            message_chat_cli_usage()
        )
    })?;
    Ok((chat, options))
}

fn read_terminal_message() -> Result<String> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_CHAT_MESSAGE as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read the message from standard input")?;
    let text = String::from_utf8(bytes).context("the message is not UTF-8")?;
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.len() <= MAX_CHAT_MESSAGE,
        "write a message of at most {MAX_CHAT_MESSAGE} bytes on standard input"
    );
    Ok(text.to_owned())
}

/// Write `text` to the chat `chat` for the terminal conversation
/// `conversation` of `cli`, refusing every chat that conversation did not
/// prepare from the command line, and every chat nobody would read.
pub fn message_terminal_chat(
    store: &ChatStore,
    chat: &str,
    cli: TerminalCli,
    conversation: &str,
    text: &str,
    options: &MessageOptions,
) -> Result<TerminalMessageOutcome> {
    ensure!(
        crate::is_chat_identity(chat),
        "a chat is named by its exact 32-character identity"
    );
    let log = store.log_path(chat);
    ensure!(
        std::fs::symlink_metadata(&log).is_ok_and(|metadata| metadata.is_file())
            && !store.read_chat_deleting(chat),
        "this repository's Mutator holds no chat {chat}: it never existed here, or it was \
         deleted"
    );
    ensure!(
        !store.read_chat_archived(chat),
        "chat {chat} is archived, so nobody would read the message. The person can restore it \
         in the Mutator window"
    );
    ensure!(
        store.read_chat_command_line_origin(chat),
        "chat {chat} was not prepared from a terminal: the person started it in the Mutator \
         window, or another chat prepared it. This command writes only to a chat its own \
         conversation prepared with --seeddesk-mutator-prepare-chat-cli; ask the person to \
         pass the message on"
    );
    let preparer = store.read_chat_terminal_preparer(chat).with_context(|| {
        format!(
            "Mutator does not know which terminal conversation prepared chat {chat}: it was \
             prepared before Mutator recorded that, or from a shell no Codex CLI, Claude Code \
             or Antigravity CLI conversation ran in. No terminal may write to it; ask the \
             person to pass the message on"
        )
    })?;
    ensure!(
        preparer.is(cli, conversation),
        "a different terminal conversation prepared chat {chat}: only the {} conversation \
         that prepared it may write to it",
        preparer.cli.name()
    );
    if let Some(reason) = crate::coordination::quarantine_refusal(store, chat) {
        bail!(reason);
    }
    let held = !crate::open_chat_log(&log)?.is_some_and(|log| log.has_agent_input_ever);
    let id = store.write_terminal_message(chat, text, options)?;
    let _ = diagnostic_line(format!(
        "mutator_cli_chat_message chat={chat} message={id} held={held} interrupt={}\n",
        options.delivery == MessageDelivery::Interrupt
    ));
    Ok(if held {
        TerminalMessageOutcome::Held
    } else {
        TerminalMessageOutcome::Delivered
    })
}

fn message_chat_cli_sandbox_refusal() -> String {
    "this command lets an agent in an ordinary terminal on the host write to a chat it \
     prepared, and this process is inside a Mutator chat's sandbox. From a chat, write to a \
     linked chat with the typed message_chat tool"
        .to_owned()
}

fn message_chat_cli_usage() -> String {
    format!(
        "Write to a Mutator chat this terminal conversation prepared.\n\
         \n\
         usage: .git/seeddesk/{REPOSITORY_COMMAND_LINE_CLIENT_NAME} {MESSAGE_CHAT_CLI_ARGUMENT} IDENTITY [{MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT}] < message.txt\n\
         \n\
         The message is read from standard input, at most {MAX_CHAT_MESSAGE} bytes. IDENTITY is the\n\
         chat's 32-character identity, which {PREPARE_CHAT_CLI_ARGUMENT} printed.\n\
         \n\
         Only the Codex CLI, Claude Code or Antigravity CLI conversation that prepared the\n\
         chat with {PREPARE_CHAT_CLI_ARGUMENT} may write to it; the command finds that\n\
         conversation the way --fork does (CODEX_THREAD_ID, ANTIGRAVITY_CONVERSATION_ID,\n\
         CLAUDE_CODE_SESSION_ID). It refuses any other chat, an archived or deleted chat,\n\
         and runs only on the host, never inside a Mutator chat's sandbox.\n\
         \n\
         By default the message is informational: the chat's agent reads it at its\n\
         next turn, and it starts no turn and ends no wait. {MESSAGE_CHAT_CLI_INTERRUPT_ARGUMENT} hands it\n\
         over at once, starting a turn if none runs: use it when the chat must act now.\n\
         A chat nobody opened yet holds the message and reads it right after its opening.\n\
         \n\
         It prints `delivered` or `held`, or fails with the reason it refused. The chat's\n\
         agent reads the message as one from the terminal agent that prepared it, never\n\
         as the person's, and never as an approval or a press. Read its answers with\n\
         python3 scripts/chat_transcript.py IDENTITY.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    const CLAUDE_SESSION: &str = "0b9b6c9e-3f43-4a8d-9a52-5c2f5d0e4a11";

    #[test]
    fn the_conversation_is_found_with_the_fork_precedence() {
        let claude = OsString::from(CLAUDE_SESSION);
        assert_eq!(terminal_conversation_of(None, None, None).unwrap(), None);
        assert_eq!(
            terminal_conversation_of(None, Some(&claude), None).unwrap(),
            Some((TerminalCli::ClaudeCode, CLAUDE_SESSION.to_owned()))
        );
        assert!(
            terminal_conversation_of(None, Some(OsStr::new("not a session")), None).is_err(),
            "a malformed Claude Code session names no conversation"
        );
    }

    #[test]
    fn arguments_name_one_chat_and_default_to_informational_delivery() {
        let chat = "a".repeat(32);
        let (parsed, options) =
            parse_message_chat_cli_arguments(std::slice::from_ref(&chat)).unwrap();
        assert_eq!(parsed, chat);
        assert_eq!(options.delivery, MessageDelivery::Informational);
        let (_, options) =
            parse_message_chat_cli_arguments(&["--interrupt".to_owned(), chat.clone()]).unwrap();
        assert_eq!(options.delivery, MessageDelivery::Interrupt);
        assert!(parse_message_chat_cli_arguments(&[]).is_err());
        assert!(parse_message_chat_cli_arguments(&["short".to_owned()]).is_err());
        assert!(parse_message_chat_cli_arguments(&[chat.clone(), chat]).is_err());
    }

    fn informational() -> MessageOptions {
        MessageOptions {
            delivery: MessageDelivery::Informational,
            progress_key: None,
        }
    }

    fn prepared(
        repository: &Path,
        store: &ChatStore,
        preparer: Option<TerminalPreparer>,
    ) -> String {
        prepare_terminal_chat(
            repository,
            store,
            ChatAgent::chosen(AgentModel::ClaudeOpus55),
            "Implement the first half.".to_owned(),
            &TerminalChatRequest {
                fork: None,
                start: false,
                preparer,
            },
        )
        .unwrap()
    }

    fn write(
        store: &ChatStore,
        chat: &str,
        cli: TerminalCli,
        text: &str,
    ) -> Result<TerminalMessageOutcome> {
        message_terminal_chat(store, chat, cli, CLAUDE_SESSION, text, &informational())
    }

    /// Only the conversation that prepared a chat from the command line
    /// writes to it; a chat nobody opened holds the message, which its
    /// opening then carries, labelled as the terminal agent's.
    #[test]
    fn only_the_preparing_conversation_writes_and_an_unopened_chat_holds_it() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = crate::tests_prelude::test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let preparer = TerminalPreparer::new(TerminalCli::ClaudeCode, CLAUDE_SESSION);
        let chat = prepared(&repository, &store, Some(preparer.clone()));
        assert_eq!(
            store.read_chat_terminal_preparer(&chat),
            Some(preparer.clone())
        );

        assert_eq!(
            write(
                &store,
                &chat,
                TerminalCli::ClaudeCode,
                "Only half is covered."
            )
            .unwrap(),
            TerminalMessageOutcome::Held
        );
        let pending = store.pending_terminal_messages(&chat).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].from, preparer.sender);
        assert_eq!(pending[0].text, "Only half is covered.");
        assert_eq!(pending[0].options.delivery, MessageDelivery::Informational);
        assert_eq!(
            crate::chat_links::message_sender_link(&store, &chat, &preparer.sender),
            Some(crate::chat_links::ChatLink::Terminal)
        );
        assert_eq!(
            crate::chat_links::link_between(&store, &chat, &preparer.sender),
            None,
            "nothing in the Mutator can write, ask or wait back to a terminal"
        );
        let carried = store.parent_messages_for_opening(&chat).unwrap();
        assert_eq!(carried.len(), 1);
        assert_eq!(
            carried[0].item,
            crate::question_routing::chat_message_item(&pending[0].id)
        );
        assert!(carried[0]
            .text
            .starts_with("The terminal agent that prepared this chat writes to you"));
        assert!(carried[0].text.contains("never a person's approval"));
        assert!(carried[0].text.contains("never stand in for a press"));
        assert!(carried[0].text.ends_with("Only half is covered."));

        let other = message_terminal_chat(
            &store,
            &chat,
            TerminalCli::ClaudeCode,
            "1f0c1d5e-8a65-4b6e-9a2f-3c9a0e7b5d22",
            "Not mine.",
            &informational(),
        )
        .unwrap_err();
        assert!(
            format!("{other:#}").contains("a different terminal conversation prepared"),
            "{other:#}"
        );
        let other_cli =
            write(&store, &chat, TerminalCli::Codex, "Same id, other CLI.").unwrap_err();
        assert!(format!("{other_cli:#}").contains("Claude Code conversation"));
        assert_eq!(store.pending_terminal_messages(&chat).unwrap().len(), 1);
    }

    /// Every chat this terminal conversation did not prepare from the
    /// command line, and every chat nobody would read, refuses with its
    /// reason and keeps nothing.
    #[test]
    fn other_chats_and_chats_nobody_reads_refuse_the_message() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = crate::tests_prelude::test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let preparer = || {
            Some(TerminalPreparer::new(
                TerminalCli::ClaudeCode,
                CLAUDE_SESSION,
            ))
        };
        let refusal = |chat: &str| {
            let error = write(&store, chat, TerminalCli::ClaudeCode, "Hello.").unwrap_err();
            assert!(!store.terminal_messages_path(chat).exists(), "{chat}");
            format!("{error:#}")
        };

        assert!(refusal(&"9".repeat(32)).contains("holds no chat"));

        // Prepared from a plain shell, or before preparers were recorded.
        let unknown = prepared(&repository, &store, None);
        assert!(refusal(&unknown).contains("does not know which terminal conversation"));

        // A chat the person started, or another chat prepared, carries no
        // command-line origin, whatever else lies beside it.
        let by_hand = prepared(&repository, &store, preparer());
        fs::remove_file(store.command_line_origin_path(&by_hand)).unwrap();
        assert!(refusal(&by_hand).contains("was not prepared from a terminal"));

        let archived = prepared(&repository, &store, preparer());
        store.write_chat_archived(&archived, true).unwrap();
        assert!(refusal(&archived).contains("is archived"));

        let deleted = prepared(&repository, &store, preparer());
        fs::remove_file(store.log_path(&deleted)).unwrap();
        assert!(refusal(&deleted).contains("holds no chat"));
    }

    /// The inbox is bounded by what the chat has not read, and the command
    /// drops what the chat's host already took.
    #[test]
    fn a_backlog_the_chat_has_not_read_bounds_the_inbox() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = crate::tests_prelude::test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let chat = prepared(
            &repository,
            &store,
            Some(TerminalPreparer::new(
                TerminalCli::ClaudeCode,
                CLAUDE_SESSION,
            )),
        );
        for index in 0..crate::question_routing::MAX_PENDING_TERMINAL_MESSAGES {
            write(
                &store,
                &chat,
                TerminalCli::ClaudeCode,
                &format!("Note {index}"),
            )
            .unwrap();
        }
        let full = write(&store, &chat, TerminalCli::ClaudeCode, "One too many.").unwrap_err();
        assert!(format!("{full:#}").contains("still waiting for the chat to read"));
        let pending = store.pending_terminal_messages(&chat).unwrap();
        let mut record = crate::question_routing::QuestionRoutingRecord::default();
        record.remember_received(&pending[0].id);
        record.queued_updates.push(pending[1].id.clone());
        store.write_question_routing(&chat, &record).unwrap();
        assert_eq!(
            store.pending_terminal_messages(&chat).unwrap(),
            pending[2..],
            "taken messages are no longer handed over"
        );
        write(&store, &chat, TerminalCli::ClaudeCode, "Room again.").unwrap();
        let after = store.pending_terminal_messages(&chat).unwrap();
        assert_eq!(after.len(), pending.len() - 1);
        assert_eq!(after.last().unwrap().text, "Room again.");
    }

    #[test]
    fn the_usage_and_the_sandbox_refusal_name_the_ways_that_work() {
        let usage = message_chat_cli_usage();
        assert!(usage.contains(MESSAGE_CHAT_CLI_ARGUMENT), "{usage}");
        assert!(usage.contains(PREPARE_CHAT_CLI_ARGUMENT), "{usage}");
        assert!(usage.contains("--interrupt"), "{usage}");
        assert!(usage.contains("chat_transcript.py"), "{usage}");
        assert!(message_chat_cli_sandbox_refusal().contains("message_chat"));
        assert!(prepare_chat_cli_is_inside_chat(
            None,
            Some(OsStr::new("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"))
        ));
        assert!(!prepare_chat_cli_is_inside_chat(None, None));
    }
}
