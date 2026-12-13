use std::sync::Arc;

use anyhow::Context as _;
use navi_rs::{Data, Error, GuildStates, Subsonic, commands, config::Config};
use poise::{CreateReply, serenity_prelude as serenity};
use songbird::SerenityInit;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,navi_rs=debug".into()),
        )
        .init();

    let config = Config::from_env()?;
    let http = reqwest::Client::builder()
        .user_agent(navi_rs::user_agent())
        .build()
        .context("building HTTP client")?;
    let subsonic = Subsonic::new(
        http.clone(),
        &config.navidrome_url,
        &config.navidrome_user,
        &config.navidrome_password,
        config.stream.clone(),
    )?;
    subsonic
        .ping()
        .await
        .with_context(|| format!("couldn't log in to Navidrome at {}", config.navidrome_url))?;
    tracing::info!("logged in to Navidrome at {}", config.navidrome_url);

    let guilds = Arc::new(GuildStates::new(
        config.default_volume,
        config.announce_tracks,
    ));
    let idle_watcher = navi_rs::player::IdleWatcher::new(guilds.clone(), config.idle_leave);
    let guild_id = config.guild_id;

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            on_error: |error| Box::pin(on_error(error)),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                let commands = &framework.options().commands;
                match guild_id {
                    Some(guild) => {
                        poise::builtins::register_in_guild(ctx, commands, guild).await?;
                        tracing::info!("registered {} commands in guild {guild}", commands.len());
                    }
                    None => {
                        poise::builtins::register_globally(ctx, commands).await?;
                        tracing::info!("registered {} commands globally", commands.len());
                    }
                }
                tracing::info!("connected to Discord as {}", ready.user.name);
                Ok(Data {
                    subsonic,
                    http,
                    guilds,
                })
            })
        })
        .build();

    let intents = serenity::GatewayIntents::GUILDS | serenity::GatewayIntents::GUILD_VOICE_STATES;
    let mut client = serenity::ClientBuilder::new(&config.discord_token, intents)
        .event_handler(idle_watcher)
        .framework(framework)
        .register_songbird()
        .await
        .context("creating Discord client")?;

    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("shutting down");
            shards.shutdown_all().await;
        }
    });

    client.start().await.context("Discord client stopped")?;
    Ok(())
}

async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    match error {
        poise::FrameworkError::Command { error, ctx, .. } => {
            tracing::warn!("/{} failed: {error:#}", ctx.command().qualified_name);
            let reply = CreateReply::default()
                .content(format!("⚠️ {error:#}"))
                .ephemeral(true);
            if let Err(e) = ctx.send(reply).await {
                tracing::error!("couldn't report error: {e}");
            }
        }
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                tracing::error!("error while handling error: {e}");
            }
        }
    }
}
