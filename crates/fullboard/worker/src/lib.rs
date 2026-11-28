mod access;
mod account;
mod alerts;
mod auth_secrets;
mod avatars;
mod catalog_page;
mod catalog_writes;
mod collections;
mod compat;
mod compute_builds;
mod compute_catalog;
#[path = "../../compute_models.rs"]
mod compute_models;
mod compute_runtime;
mod console;
mod cors;
mod database_queries;
mod databases;
mod email;
mod embeddings;
mod events;
mod graphql;
mod health;
mod http;
mod identifiers;
mod jobs;
mod jwt;
mod locale;
mod messaging;
mod migrations;
mod mock;
mod mqtt;
mod notifications;
mod oauth2_mock;
mod observability;
mod oidc_mock;
mod origin;
mod permissions;
mod ping;
mod presences;
mod project;
mod public_keys;
mod realtime;
mod records;
mod reviews;
mod runtimes;
mod s3;
mod schema_writes;
mod session;
#[path = "../../site_paths.rs"]
mod site_paths;
mod static_sites;
mod storage;
mod teams;
mod transactions;
mod upload_range;
mod usage;
mod vcs;
mod videos;
mod webhooks;
#[path = "../../worker_bundle.rs"]
mod worker_bundle;

use worker::{Context, Env, Method, Request, Response, Result, event};

use access::{Access, Scope};
pub use compute_runtime::runtime_gateway_request;
use http::error;

#[event(connect)]
async fn connect(socket: worker::Socket, env: Env, _context: Context) -> Result<()> {
    mqtt::tcp::accept(socket, &env).await
}
pub use mqtt::MqttBroker;
pub use realtime::Realtime;

#[event(fetch)]
pub async fn fetch(request: Request, env: Env, context: Context) -> Result<Response> {
    let timer = observability::Timer::start(worker::Date::now().as_millis());
    let route = observability::redact_route(&request.path());
    let method = request.method();
    let header_request_id = request.headers().get(observability::REQUEST_ID_HEADER).ok().flatten();
    let header_cf_ray = request.headers().get(observability::CF_RAY_HEADER).ok().flatten();
    let request_id = observability::request_id(header_request_id.as_deref(), header_cf_ray.as_deref());
    let response = handle_request(request, env, context).await?;
    http::log_server_error(
        &route,
        method.as_ref(),
        response.status_code(),
        &request_id,
        timer,
        observability::ErrorCategory::Internal,
    );
    let response = http::with_request_id(response, &request_id)?;
    Ok(response)
}

async fn handle_request(mut request: Request, env: Env, context: Context) -> Result<Response> {
    let internal_error = || error(500, "general_server_error", "An internal server error occurred.");
    match project::proxy::route_host(&request, &env).await {
        Ok(Some(response)) => return Ok(response),
        Ok(None) => (),
        Err(_) => return internal_error(),
    }
    if mqtt::matches(&request)? {
        return mqtt::forward(&request, &env).await.or_else(|_| internal_error());
    }
    if request.method() == Method::Options {
        return cors::Cors::preflight(&request);
    }
    if realtime::matches(&request) && request.method() == Method::Get && realtime::upgrade(&request)? {
        return realtime::forward(&request, &env).await.or_else(|_| internal_error());
    }
    let (mut response, cors, format) = match cors::Cors::inspect(&request, &env).await {
        Ok(cors) => {
            let format = compat::Plan::negotiate(
                request.headers().get("x-appwrite-response-format")?.as_deref(),
                env.var("_APP_SYSTEM_RESPONSE_FORMAT").ok().map(|value| value.to_string()).as_deref(),
                http::API_VERSION,
            );
            let response = if let Some(message) = &cors.denial {
                error(403, "general_unknown_origin", message)?
            } else {
                dispatch(&mut request, &env).await.or_else(|failure| match http::overloaded(&failure) {
                    true => http::overload_response(),
                    false => internal_error(),
                })?
            };
            // Off the `/v1` routes the reference answers every error with its
            // HTML error view (app/controllers/general.php:1574-1592).
            let response = static_sites::error_view::convert(&request, &env, response).await?;
            let response = http::wire_response_datetimes(response)?;
            (response, cors, format)
        }
        Err(_) => (internal_error()?, cors::Cors::default(), compat::Plan::default()),
    };
    cors.apply(&mut response, &request, false)?;
    if let Some(warning) = &format.warning {
        response.headers_mut().set("X-Appwrite-Warning", warning)?;
    }
    let mutating = matches!(request.method(), Method::Post | Method::Put | Method::Patch | Method::Delete);
    // Project settings and keys are cached per isolate (`access::cache`); a write
    // that can change them clears the cache so this isolate sees it at once.
    if mutating && (200..300).contains(&response.status_code()) {
        let path = request.path();
        if path.starts_with("/v1/project") || path.starts_with("/v1/organization") || path.starts_with("/v1/console") {
            access::cache::forget_all();
        }
    }
    if (200..300).contains(&response.status_code())
        && mutating
        && let Ok(project) = project::event_project(&request)
    {
        let path = request.path();
        let wake_messages = path == "/v1/graphql"
            || path.starts_with("/v1/messaging/messages/") && matches!(request.method(), Method::Post | Method::Patch);
        context.wait_until(async move {
            if wake_messages && let Err(error) = messaging::dispatch::announce(&env, Some(&project)).await {
                worker::console_error!("Failed to enqueue due messages; Cron will retry: {error}");
            }
            if let Err(error) = events::publish_project(&env, &project).await {
                worker::console_error!("Failed to enqueue platform events; the scheduler will retry: {error}");
            }
        });
    }
    Ok(response)
}

async fn dispatch(request: &mut Request, env: &Env) -> Result<Response> {
    if realtime::matches(request) {
        return realtime::forward(request, env).await;
    }
    if graphql::matches(request) {
        return graphql::respond(request, env).await;
    }
    dispatch_rest(request, env).await
}

async fn dispatch_rest(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    if ping::matches(request) {
        return ping::respond(request, env).await;
    }
    if embeddings::matches(&path) {
        return embeddings::respond(&mut *request, env).await;
    }
    if avatars::matches(&path) {
        return avatars::respond(&mut *request, env).await;
    }
    if alerts::matches(&path) {
        return alerts::respond(&mut *request, env).await;
    }
    if s3::matches(&path) {
        return s3::respond(&mut *request, env).await;
    }
    if vcs::matches(&path) {
        return vcs::respond(&mut *request, env).await;
    }
    if migrations::matches(&path) {
        return migrations::respond(&mut *request, env).await;
    }
    if notifications::matches(&path) {
        return notifications::respond(&mut *request, env).await;
    }
    if reviews::matches(&path) {
        return reviews::respond(&mut *request, env).await;
    }
    if usage::matches(&path) {
        return usage::respond(&mut *request, env).await;
    }
    if videos::matches(&path) {
        return videos::respond(&mut *request, env).await;
    }
    if let Some(route) = console::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = oidc_mock::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = oauth2_mock::Route::lookup(&request.method(), &path) {
        return route.respond(request, env);
    }
    if let Some(route) = project::directory::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = project::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = messaging::targets::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = messaging::providers::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = messaging::messages::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = messaging::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = presences::Route::lookup(request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = teams::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = account::identities::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if account::matches_route(request.method(), &path) {
        return account::respond(request, env, &path).await;
    }
    if let Some(user) = account::jwts::user_route(&request.method(), &path) {
        return account::jwts::user_create(request, env, user).await;
    }
    if let Some(route) = account::user_sessions::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some(route) = account::users::Route::lookup(&request.method(), &path) {
        return route.respond(request, env).await;
    }
    if let Some((user, challenge)) = account::mfa::custom_route(request.method(), &path) {
        return account::mfa::custom_code(request, env, user, challenge).await;
    }
    if let Some(user) = account::mfa::user_factors_route(request.method(), &path) {
        return account::mfa::user_factors(request, env, user).await;
    }

    if let Some(route) = catalog_writes::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }

    if let Some(route) = schema_writes::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }

    if let Some(route) = storage::push::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }
    if let Some(route) = storage::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }

    if let Some(route) = storage::tokens::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }

    if let Some(route) = transactions::Route::lookup(&path, request.method()) {
        return route.respond(request, env).await;
    }

    if let Some(route) = records::Route::lookup(&path)
        && route.supports(request.method())
    {
        return route.respond(request, env).await;
    }

    if request.method() == Method::Get {
        if let Some(route) = collections::Route::lookup(&path) {
            return route.respond(request, env).await;
        }
        if let Some(route) = databases::Route::lookup(&path) {
            return route.respond(request, env).await;
        }
        if let Some(route) = locale::Route::lookup(&path) {
            if let Access::Denied(denial) = access::require(request, env, Scope::LocaleRead).await? {
                return denial.response();
            }
            let default_locale = env.var("APP_LOCALE")?.to_string();
            return route.respond(request, &default_locale);
        }

        if let Some(route) = health::Route::lookup(&path) {
            if matches!(route, health::Route::Usage | health::Route::Stats) {
                // Instance-wide aggregates: the handler requires a console
                // administrator. They bypass the project-key scope check so a
                // console session, including mode=admin, reaches that check.
                return route.respond(request, env).await;
            }
            let scope = match route {
                health::Route::Version => Scope::Public,
                _ => Scope::HealthRead,
            };
            if let Access::Denied(denial) = access::require(request, env, scope).await? {
                return denial.response();
            }
            return route.respond(request, env).await;
        }
    }

    if mock::matches(&path) {
        return mock::respond(&mut *request, env).await;
    }

    if webhooks::matches(&path) {
        return webhooks::respond(&mut *request, env).await;
    }

    http::route_not_found()
}
