use std::sync::{Arc, OnceLock};

use anyhow::Context as _;
use navi_rs::{
    Data, Error, GuildStates, Subsonic, TealClient, commands, config::Config, db::SqliteStore, web,
};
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

    let db = SqliteStore::open(&config.database_path)?;
    let teal = Arc::new(TealClient::new(
        db.clone(),
        http.clone(),
        subsonic.clone(),
        config.public_url.clone(),
        config.scrobble_skip_deafened,
    )?);

    let guilds = Arc::new(GuildStates::new(
        config.default_volume,
        config.announce_tracks,
    ));
    let idle_watcher = navi_rs::player::IdleWatcher::new(guilds.clone(), config.idle_leave);
    let interaction_handler =
        navi_rs::player::InteractionHandler::new(guilds.clone(), subsonic.clone());
    let guild_id = config.guild_id;
    let app_id = Arc::new(OnceLock::new());
    let app_id_setup = app_id.clone();
    let web_subsonic = subsonic.clone();
    let web_http = http.clone();
    let web_guilds = guilds.clone();
    let web_teal = teal.clone();
    let setup_db = db.clone();
    let shutdown_db = db.clone();
    let shutdown_guilds = guilds.clone();

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            on_error: |error| Box::pin(on_error(error)),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                let _ = app_id_setup.set(ready.application.id.get());
                let commands = &framework.options().commands;
                let mut cleared_guilds = 0usize;
                for unavailable in &ready.guilds {
                    if guild_id == Some(unavailable.id) {
                        continue;
                    }
                    match unavailable.id.set_commands(ctx, Vec::new()).await {
                        Ok(_) => cleared_guilds += 1,
                        Err(e) => tracing::warn!(
                            guild = %unavailable.id,
                            "failed to clear guild commands: {e}"
                        ),
                    }
                }
                if cleared_guilds > 0 {
                    tracing::info!("cleared local commands in {cleared_guilds} guild(s)");
                }
                let reg_result = match guild_id {
                    Some(guild) => {
                        match register_globally_preserving_entry_point(ctx, &[]).await {
                            Ok(preserved) => {
                                if preserved > 0 {
                                    tracing::info!(
                                        "cleared global commands (preserved {preserved} entry point command(s))"
                                    );
                                } else {
                                    tracing::info!("cleared global commands");
                                }
                            }
                            Err(e) => tracing::warn!("failed to clear global commands: {e}"),
                        }
                        poise::builtins::register_in_guild(ctx, commands, guild)
                            .await
                            .map(|()| {
                                format!("registered {} commands in guild {guild}", commands.len())
                            })
                    }
                    None => register_globally_preserving_entry_point(ctx, commands)
                        .await
                        .map(|preserved| {
                            if preserved > 0 {
                                format!(
                                    "registered {} commands globally (preserved {preserved} entry point command(s))",
                                    commands.len()
                                )
                            } else {
                                format!("registered {} commands globally", commands.len())
                            }
                        }),
                };
                match reg_result {
                    Ok(msg) => tracing::info!("{msg}"),
                    Err(e) => tracing::error!("failed to register commands: {e}"),
                }
                tracing::info!("connected to Discord as {}", ready.user.name);
                if let Some(sb) = songbird::get(ctx).await {
                    let restore_ctx = ctx.clone();
                    let restore_guilds = guilds.clone();
                    let restore_subsonic = subsonic.clone();
                    let restore_http = http.clone();
                    let restore_teal = teal.clone();
                    let restore_db = setup_db.clone();
                    tokio::spawn(async move {
                        navi_rs::player::restore_guild_queues(
                            restore_ctx,
                            sb,
                            restore_guilds,
                            restore_subsonic,
                            restore_http,
                            restore_teal,
                            restore_db,
                        )
                        .await;
                    });
                }
                Ok(Data {
                    subsonic,
                    http,
                    guilds,
                    teal,
                })
            })
        })
        .build();

    let intents = serenity::GatewayIntents::GUILDS | serenity::GatewayIntents::GUILD_VOICE_STATES;
    let mut client = serenity::ClientBuilder::new(&config.discord_token, intents)
        .event_handler(idle_watcher)
        .event_handler(interaction_handler)
        .framework(framework)
        .register_songbird()
        .await
        .context("creating Discord client")?;

    let songbird = client
        .data
        .read()
        .await
        .get::<songbird::SongbirdKey>()
        .cloned()
        .context("songbird missing from client data")?;

    let shutdown_songbird = songbird.clone();
    navi_rs::player::spawn_persistence_loop(songbird.clone(), web_guilds.clone(), db);

    let web_state = web::WebState {
        subsonic: web_subsonic,
        http: web_http,
        serenity_http: client.http.clone(),
        serenity_cache: client.cache.clone(),
        guilds: web_guilds,
        songbird,
        teal: web_teal,
        app_id,
        dev_guild_id: guild_id.map(|g| g.get()),
        oauth_secret: config.discord_oauth_secret.clone(),
        public_url: config.public_url.clone(),
        sessions: Arc::default(),
    };
    tokio::spawn(async move {
        if let Err(e) = web::serve(config.http_bind, web_state).await {
            tracing::error!("Activity HTTP server stopped: {e:#}");
        }
    });

    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                match sigterm.as_mut() {
                    Some(s) => { s.recv().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
        tracing::info!("shutting down");
        shutdown_guilds.begin_shutdown();
        navi_rs::player::persist_active_queues(&shutdown_songbird, &shutdown_guilds, &shutdown_db)
            .await;
        shards.shutdown_all().await;
    });

    client.start().await.context("Discord client stopped")?;
    Ok(())
}

async fn register_globally_preserving_entry_point(
    ctx: &serenity::Context,
    commands: &[poise::Command<Data, Error>],
) -> Result<usize, serenity::Error> {
    let mut builders = poise::builtins::create_application_commands(commands);
    let existing = serenity::Command::get_global_commands_with_localizations(ctx).await?;
    let mut preserved = 0;

    for cmd in existing {
        if cmd.kind != serenity::CommandType::PrimaryEntryPoint {
            continue;
        }
        let mut entry = serenity::CreateCommand::new(cmd.name)
            .kind(serenity::CommandType::PrimaryEntryPoint)
            .nsfw(cmd.nsfw);
        if !cmd.description.is_empty() {
            entry = entry.description(cmd.description);
        }
        if let Some(localizations) = cmd.name_localizations {
            for (locale, value) in localizations {
                entry = entry.name_localized(locale, value);
            }
        }
        if let Some(localizations) = cmd.description_localizations {
            for (locale, value) in localizations {
                entry = entry.description_localized(locale, value);
            }
        }
        if let Some(perms) = cmd.default_member_permissions {
            entry = entry.default_member_permissions(perms);
        }
        if !cmd.integration_types.is_empty() {
            entry = entry.integration_types(cmd.integration_types);
        }
        if let Some(contexts) = cmd.contexts {
            entry = entry.contexts(contexts);
        }
        if let Some(handler) = cmd.handler {
            entry = entry.handler(handler);
        }
        builders.push(entry);
        preserved += 1;
    }

    serenity::Command::set_global_commands(ctx, builders).await?;
    Ok(preserved)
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
