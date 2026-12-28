//! `luna-cli`: talk to a running Luna server from the terminal.
//!
//! The reply goes to stdout; tool activity, thinking and errors go to stderr, so
//! the output can be piped.

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use luna_thin_ui::client::ws_client::EventReceiver;
use luna_thin_ui::client::{LunaWsClient, ServerConfig};
use luna_thin_ui::server::dto::{ClientCommand, ConversationSummary, ServerEvent};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

/// How long to wait for answers that don't involve the model.
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Parser)]
#[command(name = "luna-cli", version, about = "Talk to a running Luna server")]
struct Cli {
    /// Message to send. Without one, starts an interactive chat. Piped input is
    /// appended to the message.
    message: Vec<String>,

    /// Continue the most recent conversation
    #[arg(short, long, conflicts_with = "conversation")]
    r#continue: bool,

    /// Continue the conversation with this id
    #[arg(short = 'C', long, value_name = "ID")]
    conversation: Option<String>,

    /// Use this profile instead of the server's default
    #[arg(short, long)]
    profile: Option<String>,

    /// List recent conversations and exit
    #[arg(short, long)]
    list: bool,

    /// List profiles and exit
    #[arg(long)]
    profiles: bool,

    /// Show the model's thinking
    #[arg(short, long)]
    verbose: bool,

    /// Connection settings [default: ~/.config/luna_thin_ui/server_config.toml]
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

struct Session {
    client: LunaWsClient,
    events: EventReceiver,
    conversation_id: Option<String>,
    verbose: bool,
}

fn load_config(path: Option<PathBuf>) -> Result<ServerConfig> {
    let path = path.unwrap_or_else(ServerConfig::config_path);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("Cannot read {} (run luna-quick-setup, or pass --config)", path.display()))?;
    toml::from_str(&text).with_context(|| format!("Invalid config {}", path.display()))
}

impl Session {
    async fn connect(config: ServerConfig, verbose: bool) -> Result<Self> {
        let address = format!("{}:{}", config.host, config.port);
        let local = config.is_local_rest_host();
        let mut client = LunaWsClient::new();
        let connected = client
            .connect(config)
            .await
            .map_err(|e| anyhow!("Cannot connect to Luna at {address}: {e}"))?;
        if let Some(warning) = connected.insecure_warning.filter(|_| !local) {
            eprintln!("Warning: {warning}");
        }
        let events = client.subscribe().context("Connection closed")?;
        Ok(Self { client, events, conversation_id: None, verbose })
    }

    async fn next(&mut self) -> Result<ServerEvent> {
        loop {
            match self.events.recv().await {
                Ok(event) => return Ok(event),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => bail!("The server closed the connection"),
            }
        }
    }

    /// Send a command and wait for the event that answers it.
    async fn request<T>(&mut self, command: ClientCommand, pick: impl Fn(ServerEvent) -> Option<T>) -> Result<T> {
        self.client.send(command);
        let answer = async {
            loop {
                match self.next().await? {
                    ServerEvent::Error { message } => bail!(message),
                    event => {
                        if let Some(found) = pick(event) {
                            return Ok(found);
                        }
                    }
                }
            }
        };
        tokio::time::timeout(REPLY_TIMEOUT, answer).await.context("The server did not answer")?
    }

    async fn conversations(&mut self, limit: u32) -> Result<Vec<ConversationSummary>> {
        let command = ClientCommand::ListConversations {
            query: None,
            limit: Some(limit),
            offset: None,
            include_internal: None,
        };
        self.request(command, |event| match event {
            ServerEvent::ConversationsList { conversations } => Some(conversations),
            _ => None,
        })
        .await
    }

    async fn open(&mut self, conversation_id: String) -> Result<()> {
        let command = ClientCommand::LoadConversation { conversation_id };
        let conversation = self
            .request(command, |event| match event {
                ServerEvent::ConversationLoaded { conversation } => Some(conversation),
                _ => None,
            })
            .await?;
        eprintln!("Continuing \"{}\"", conversation.title);
        self.conversation_id = Some(conversation.id);
        Ok(())
    }

    /// Send one message and print the reply as it arrives. Ctrl-C stops the reply.
    async fn ask(&mut self, content: String) -> Result<()> {
        self.client.send(ClientCommand::SendMessage {
            conversation_id: self.conversation_id.clone(),
            content,
            attachment_ids: None,
            internal: None,
        });
        // Text of the current model turn already printed; tools split a reply into turns.
        let mut printed = false;
        let mut thinking = false;
        loop {
            let event = tokio::select! {
                event = self.next() => event?,
                _ = tokio::signal::ctrl_c() => {
                    self.client.send(ClientCommand::StopStreaming { conversation_id: self.conversation_id.clone() });
                    // Let the command reach the server even if we exit right after.
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        while !matches!(self.next().await, Ok(ServerEvent::StreamingStopped { .. }) | Err(_)) {}
                    }).await;
                    println!();
                    bail!("Stopped");
                }
            };
            match event {
                ServerEvent::ConversationCreated { conversation_id } => self.conversation_id = Some(conversation_id),
                ServerEvent::ReasoningContentDelta { chunk, .. } => {
                    if self.verbose {
                        eprint!("{chunk}");
                    } else if !thinking {
                        eprintln!("[thinking]");
                    }
                    thinking = true;
                }
                ServerEvent::AssistantDelta { chunk, .. } => {
                    if self.verbose && thinking {
                        eprintln!("\n");
                    }
                    thinking = false;
                    print!("{chunk}");
                    std::io::stdout().flush()?;
                    printed = true;
                }
                ServerEvent::AssistantComplete { content, .. } => {
                    if !printed {
                        print!("{content}");
                    }
                    if printed || !content.is_empty() {
                        println!();
                    }
                    printed = false;
                    thinking = false;
                }
                ServerEvent::ToolStarted { name, params_json, .. } => {
                    if printed {
                        println!();
                        printed = false;
                    }
                    eprintln!("[{name}] {params_json}");
                }
                ServerEvent::ToolError { name, error, .. } => eprintln!("[{name}] failed: {error}"),
                ServerEvent::Info { message } => eprintln!("{message}"),
                ServerEvent::Error { message } => bail!(message),
                ServerEvent::ConversationComplete { .. } | ServerEvent::StreamingStopped { .. } => return Ok(()),
                _ => {}
            }
        }
    }

    async fn chat(&mut self) -> Result<()> {
        eprintln!("Connected. Ctrl-C stops a reply, Ctrl-D quits.");
        loop {
            eprint!("\n> ");
            let line = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map(|read| (read > 0).then_some(line))
            })
            .await??;
            let Some(line) = line else {
                eprintln!();
                return Ok(());
            };
            if line.trim().is_empty() {
                continue;
            }
            if let Err(e) = self.ask(line.trim().to_string()).await {
                if !self.client.is_connected() {
                    return Err(e);
                }
                eprintln!("{e:#}");
            }
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let mut message = cli.message.join(" ");
    let listing = cli.list || cli.profiles;
    if !listing && !std::io::stdin().is_terminal() {
        let mut piped = String::new();
        std::io::stdin().read_to_string(&mut piped)?;
        if !message.is_empty() && !piped.trim().is_empty() {
            message.push_str("\n\n");
        }
        message.push_str(piped.trim());
        if message.is_empty() {
            bail!("Nothing to send");
        }
    }

    let mut session = Session::connect(load_config(cli.config)?, cli.verbose).await?;
    if cli.list {
        for c in session.conversations(20).await? {
            println!("{}  {}", c.id, c.title);
        }
        return Ok(());
    }
    if cli.profiles {
        let (profiles, default) = session
            .request(ClientCommand::ListProfiles, |event| match event {
                ServerEvent::ProfilesList { profiles, default_profile } => Some((profiles, default_profile)),
                _ => None,
            })
            .await?;
        for p in profiles {
            println!("{p}{}", if p == default { "  (default)" } else { "" });
        }
        return Ok(());
    }

    if let Some(id) = cli.conversation {
        session.open(id).await?;
    } else if cli.r#continue {
        let latest = session.conversations(1).await?.into_iter().next().context("No conversation to continue")?;
        session.open(latest.id).await?;
    }
    if let Some(profile) = cli.profile {
        session
            .request(ClientCommand::ChangeProfile { profile }, |event| {
                matches!(event, ServerEvent::ProfileChanged { .. }).then_some(())
            })
            .await?;
    }

    if message.is_empty() { session.chat().await } else { session.ask(message).await }
}

#[tokio::main]
async fn main() {
    let result = run(Cli::parse()).await;
    if let Err(e) = &result {
        eprintln!("{e:#}");
    }
    // Exit directly: a pending stdin read would otherwise keep the runtime alive.
    std::process::exit(i32::from(result.is_err()));
}
