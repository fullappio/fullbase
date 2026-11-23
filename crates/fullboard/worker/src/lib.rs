mod access;
mod account;
mod auth_secrets;
mod catalog_page;
mod catalog_writes;
mod collections;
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
mod events;
mod graphql;
mod health;
mod http;
mod identifiers;
mod jwt;
mod locale;
mod messaging;
mod mqtt;
mod oauth2_mock;
mod oidc_mock;
mod origin;
mod permissions;
mod presences;
mod project;
mod public_keys;
mod realtime;
mod records;
mod runtimes;
mod schema_writes;
mod session;
#[path = "../../site_paths.rs"]
mod site_paths;
mod static_sites;
mod storage;
mod teams;
mod transactions;
mod upload_range;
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
pub async fn fetch(mut request: Request, env: Env, context: Context) -> Result<Response> {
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
    let (mut response, cors) = match cors::Cors::inspect(&request, &env).await {
        Ok(cors) => {
            let response = if let Some(message) = &cors.denial {
                error(403, "general_unknown_origin", message)?
            } else {
                dispatch(&mut request, &env).await.or_else(|_| internal_error())?
            };
            (response, cors)
        }
        Err(_) => (internal_error()?, cors::Cors::default()),
    };
    cors.apply(&mut response, &request, false)?;
    if (200..300).contains(&response.status_code())
        && matches!(request.method(), Method::Post | Method::Put | Method::Patch | Method::Delete)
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
            let scope = match route {
                health::Route::Version => Scope::Public,
                _ => Scope::HealthRead,
            };
            if let Access::Denied(denial) = access::require(request, env, scope).await? {
                return denial.response();
            }
            return route.respond(env).await;
        }
    }

    http::route_not_found()
}
