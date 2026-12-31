use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use gateway_core::config::{AuthMode, Channel, Protocol, TimeWindow};
use gateway_core::proxy::{build_router, spawn_log_cleanup, GatewayOptions, GatewayState};
use gateway_core::stats;
use gateway_core::store::Store;
use gateway_core::upstream::test_channel;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "model-hub", about = "Local unified LLM gateway")]
struct Cli {
    #[arg(long, global = true, default_value_os_t = default_data_dir())]
    data_dir: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 启动本地网关服务
    Serve {
        #[arg(long, default_value = "127.0.0.1:13456")]
        bind: String,
        #[arg(long)]
        admin_token: Option<String>,
    },
    /// 生成本地 API Key
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// 管理上游通道
    Channel {
        #[command(subcommand)]
        action: ChannelAction,
    },
    /// 查看用量统计
    Stats {
        #[arg(long, default_value_t = 30)]
        days: i64,
    },
}

#[derive(Subcommand)]
enum KeyAction {
    Add { name: String },
    List,
    Delete { id: String },
}

#[derive(ValueEnum, Clone)]
enum ProtoArg {
    Openai,
    Anthropic,
}

#[derive(ValueEnum, Clone)]
enum AuthModeArg {
    ApiKey,
    Token,
}

#[derive(Subcommand)]
enum ChannelAction {
    List,
    Add {
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value = "")]
        name: String,
        #[arg(long)]
        virtual_model: String,
        #[arg(long, value_enum, default_value_t = ProtoArg::Openai)]
        protocol: ProtoArg,
        #[arg(long)]
        base_url: String,
        #[arg(long, default_value = "")]
        api_key: String,
        #[arg(long, value_enum, default_value_t = AuthModeArg::ApiKey)]
        auth_mode: AuthModeArg,
        #[arg(long)]
        upstream_model: String,
        #[arg(long, default_value_t = 0)]
        priority: i32,
        /// 多个时间段用分号分隔，如 "09:00-12:00;14:00-23:00"
        #[arg(long, default_value = "")]
        windows: String,
        /// 关闭上游思考/推理（Anthropic 协议），加快首字响应
        #[arg(long, default_value_t = false)]
        disable_thinking: bool,
    },
    Delete {
        id: String,
    },
    Test {
        id: String,
    },
}

fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("model-hub")
}

pub fn run() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(amain())
}

async fn amain() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let store = Store::open(&cli.data_dir.join("gateway.db"))?;

    match cli.command {
        Commands::Serve { bind, admin_token } => {
            let opts = GatewayOptions {
                bind: bind.clone(),
                data_dir: cli.data_dir,
                admin_token,
            };
            let state = GatewayState::new(&opts)?;
            spawn_log_cleanup(&state);
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            println!("Model Hub listening on http://{}", bind);
            println!("Admin token: {}", state.admin_token);
            println!(
                "Local API key required for /v1/*; create one with: model-hub key add default"
            );
            axum::serve(listener, build_router(state)).await?;
        }
        Commands::Key { action } => match action {
            KeyAction::Add { name } => {
                let (id, key) = store.create_key(&name)?;
                println!("id:  {}\nkey: {}", id, key);
            }
            KeyAction::List => {
                for k in store.list_keys()? {
                    println!(
                        "{}\t{}\tenabled={}\t{}",
                        k.id, k.name, k.enabled, k.created_at
                    );
                }
            }
            KeyAction::Delete { id } => {
                store.delete_key(&id)?;
                println!("deleted key {}", id);
            }
        },
        Commands::Channel { action } => match action {
            ChannelAction::List => {
                for ch in store.list_channels()? {
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{} -> {}\tpriority={}\twindows={}",
                        ch.id,
                        ch.name,
                        ch.virtual_model,
                        ch.protocol.as_str(),
                        ch.auth_mode.as_str(),
                        ch.base_url,
                        ch.upstream_model,
                        ch.priority,
                        ch.allowed_windows.len()
                    );
                }
            }
            ChannelAction::Add {
                id,
                name,
                virtual_model,
                protocol,
                base_url,
                api_key,
                auth_mode,
                upstream_model,
                priority,
                windows,
                disable_thinking,
            } => {
                let allowed_windows: Vec<TimeWindow> = windows
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let (a, b) = s.split_once('-').unwrap_or((s, s));
                        TimeWindow {
                            start: a.to_string(),
                            end: b.to_string(),
                            days: vec![],
                        }
                    })
                    .collect();
                let ch = Channel {
                    id: id.unwrap_or_else(|| format!("ch-{}", &hex::encode(rand_bytes(6)))),
                    name: if name.is_empty() {
                        virtual_model.clone()
                    } else {
                        name
                    },
                    virtual_model,
                    protocol: match protocol {
                        ProtoArg::Openai => Protocol::OpenAi,
                        ProtoArg::Anthropic => Protocol::Anthropic,
                    },
                    base_url,
                    api_key,
                    auth_mode: match auth_mode {
                        AuthModeArg::ApiKey => AuthMode::ApiKey,
                        AuthModeArg::Token => AuthMode::Token,
                    },
                    upstream_model,
                    timeout_secs: 120,
                    headers: HashMap::new(),
                    priority,
                    allowed_windows,
                    enabled: true,
                    disable_thinking,
                };
                store.upsert_channel(&ch)?;
                println!("saved channel {}", ch.id);
            }
            ChannelAction::Delete { id } => {
                store.delete_channel(&id)?;
                println!("deleted channel {}", id);
            }
            ChannelAction::Test { id } => {
                let ch = store
                    .get_channel(&id)?
                    .ok_or_else(|| anyhow::anyhow!("channel not found"))?;
                let r = test_channel(&ch).await;
                println!("{}", serde_json::to_string_pretty(&r)?);
            }
        },
        Commands::Stats { days } => {
            let s = stats::summary(&store, days)?;
            println!(
                "requests={} ok={} failed={} in={} out={} cache_read={}",
                s.total_requests,
                s.success_requests,
                s.failed_requests,
                s.total_in_tokens,
                s.total_out_tokens,
                s.total_cache_read_tokens
            );
            for row in stats::by_channel(&store, days)? {
                println!(
                    "  [{}] {} -> {} | req={} in={} out={} avg_ms={}",
                    row.channel_name.unwrap_or_default(),
                    row.virtual_model,
                    row.upstream_model.unwrap_or_default(),
                    row.requests,
                    row.in_tokens,
                    row.out_tokens,
                    row.avg_latency_ms
                );
            }
        }
    }
    Ok(())
}

fn rand_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}
