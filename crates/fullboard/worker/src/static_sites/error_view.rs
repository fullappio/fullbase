//! The reference router's HTML error pages.
//!
//! `app/controllers/general.php` answers every error of a request whose
//! matched route is not a `/v1` route (the router's own exceptions, a site or
//! function domain, `/_appwrite/authorize`, an unknown path) with
//! `app/views/general/error.phtml`, and the branded 404 of a static site with
//! `app/views/general/404.phtml` (general.php:731, 757-768, 1569-1592). Both
//! templates are rendered here from the frozen files and minified exactly as
//! `Utopia\Http\View::render()` does (packages/http/src/View.php:215-268), so a
//! page carries the same bytes as the reference. String parameters are escaped
//! when they are set (`View::setParam()` applies `htmlspecialchars(ENT_QUOTES)`),
//! the texts the template itself assigns are printed as written.

use serde_json::Value;
use worker::{Env, Method, Request, Response, Result, d1::D1Type};

use crate::origin;

const ERROR_TEMPLATE: &str = include_str!("../../../../../app/views/general/error.phtml");
const NOT_FOUND_TEMPLATE: &str = include_str!("../../../../../app/views/general/404.phtml");
/// The console project's name (app/config/console.php `name`), which titles an
/// error of a request that names no project.
const CONSOLE_NAME: &str = "Appwrite";

/// A call to action the reference attaches to an exception
/// (`Appwrite\Extend\Exception::addCTA()`), rendered as a button.
pub(crate) struct Cta {
    pub label: String,
    pub url: String,
}

/// The parameters `general.php` sets on the error view.
pub(crate) struct ErrorView<'a> {
    pub title: &'a str,
    pub kind: &'a str,
    pub code: u16,
    pub message: &'a str,
    pub ctas: &'a [Cta],
    pub development: bool,
}

/// What error.phtml reads from the environment for its icon links
/// (error.phtml:18-26).
pub(crate) struct Host {
    https: bool,
    development: bool,
    console_hostname: String,
}

impl Host {
    pub(crate) fn from_env(env: &Env) -> Self {
        let read = |name: &str| env.var(name).ok().map(|value| value.to_string());
        Self {
            https: read("_APP_OPTIONS_FORCE_HTTPS").as_deref() != Some("disabled"),
            development: read("_APP_ENV").as_deref() == Some("development"),
            console_hostname: read("_APP_CONSOLE_DOMAIN")
                .or_else(|| read("_APP_DOMAIN"))
                .unwrap_or_else(|| "localhost".to_owned()),
        }
    }

    fn url(&self) -> String {
        let protocol = if self.https { "https" } else { "http" };
        // error.phtml:22-25: a development install always links localhost.
        let hostname = if self.development { "localhost" } else { &self.console_hostname };
        format!("{protocol}://{hostname}")
    }
}

/// `app/views/general/404.phtml` as `View::render()` answers it.
pub(crate) fn not_found_page() -> String {
    minify(NOT_FOUND_TEMPLATE)
}

/// `app/views/general/error.phtml` as `View::render()` answers it.
pub(crate) fn render(view: &ErrorView<'_>, host: &Host) -> Result<String> {
    let header_end = ERROR_TEMPLATE.find("?>").ok_or("error view template has no PHP header")?;
    let nodes = parse(swallow_newline(&ERROR_TEMPLATE[header_end + 2..]))?;
    let context = Context::new(view, host);
    let mut output = String::with_capacity(ERROR_TEMPLATE.len());
    context.emit(&nodes, None, &mut output)?;
    Ok(minify(&output))
}

/// The development flag the reference error handler passes (`Http::isDevelopment()`).
pub(crate) fn development(env: &Env) -> bool {
    origin::variable(env, "_APP_ENV").as_deref() == Some("development")
}

/// The title the reference error handler sets: the request's project name,
/// the console's when the request names none (general.php:1584,
/// app/init/resources/request.php `project`).
pub(crate) async fn request_title(request: &Request, env: &Env) -> String {
    let header = request.headers().get("x-appwrite-project").ok().flatten().unwrap_or_default();
    let project = if header.is_empty() {
        request
            .url()
            .ok()
            .and_then(|url| url.query_pairs().find(|(name, _)| name == "project").map(|(_, value)| value.into_owned()))
            .unwrap_or_default()
    } else {
        header
    };
    if project.is_empty() || project == "console" {
        return format!("{CONSOLE_NAME} - Error");
    }
    format!("{} - Error", project_name(env, &project).await)
}

/// A project's name as the error views print it; a missing project prints
/// nothing, as PHP concatenates a null name.
pub(crate) async fn project_name(env: &Env, project: &str) -> String {
    let lookup = async {
        env.d1("PLATFORM")?
            .prepare("SELECT coalesce(display_name,'') AS name FROM platform_projects WHERE id=?1")
            .bind_refs([&D1Type::Text(project)])?
            .first::<String>(Some("name"))
            .await
    };
    lookup.await.ok().flatten().unwrap_or_default()
}

/// The HTML response general.php writes for an error page (general.php:1564-1592,
/// `Response::html()`).
pub(crate) fn response(request: &Request, status: u16, html: String) -> Result<Response> {
    let length = html.len();
    let mut response =
        if request.method() == Method::Head { Response::empty()? } else { Response::from_bytes(html.into_bytes())? }
            .with_status(status);
    let headers = response.headers_mut();
    headers.set("Content-Type", "text/html; charset=UTF-8")?;
    headers.set("Content-Length", &length.to_string())?;
    headers.set("Cache-Control", "no-cache, no-store, must-revalidate")?;
    headers.set("Expires", "0")?;
    headers.set("Pragma", "no-cache")?;
    Ok(response)
}

/// The error page of one router error, titled by the request's project.
pub(crate) async fn page(
    request: &Request,
    env: &Env,
    status: u16,
    kind: &str,
    message: &str,
    ctas: &[Cta],
) -> Result<Response> {
    // general.php:1505-1526: only these codes are published; any other error
    // is a generic 500 "Server Error".
    let (status, message) = match status {
        400 | 401 | 402 | 403 | 404 | 405 | 408 | 409 | 410 | 412 | 416 | 422 | 424 | 429 | 451 | 501 | 503 => {
            (status, message)
        }
        _ => (500, "Server Error"),
    };
    let title = request_title(request, env).await;
    let view = ErrorView { title: &title, kind, code: status, message, ctas, development: development(env) };
    response(request, status, render(&view, &Host::from_env(env))?)
}

/// A router error: JSON when the request path is an API (`/v1`) route, the
/// HTML page otherwise (general.php:1574-1577).
pub(crate) async fn router_error(
    request: &Request,
    env: &Env,
    status: u16,
    kind: &str,
    message: &str,
    ctas: &[Cta],
) -> Result<Response> {
    if api_path(&request.path()) {
        return crate::http::error(status, kind, message);
    }
    page(request, env, status, kind, message, ctas).await
}

/// Whether the reference would answer an error on this path with its JSON
/// model rather than the page: only `/v1` routes do.
pub(crate) fn api_path(path: &str) -> bool {
    path.starts_with("/v1")
}

/// Turns a JSON error answer (`http::error`) into the page the reference
/// renders for a non-`/v1` request. Any other response is returned unchanged.
pub(crate) async fn convert(request: &Request, env: &Env, mut response: Response) -> Result<Response> {
    let status = response.status_code();
    let json = response
        .headers()
        .get("Content-Type")?
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
    if status < 400 || !json || api_path(&request.path()) {
        return Ok(response);
    }
    let bytes = response.bytes().await?;
    let body = serde_json::from_slice::<Value>(&bytes).ok();
    let field = |name: &str| body.as_ref().and_then(|body| body.get(name)).and_then(Value::as_str);
    let (Some(kind), Some(message)) = (field("type"), field("message")) else {
        let mut rebuilt = Response::from_bytes(bytes)?.with_status(status);
        *rebuilt.headers_mut() = response.headers().clone();
        return Ok(rebuilt);
    };
    page(request, env, status, kind, message, &[]).await
}

/// Writes the reference `View::render()` minification (View.php:239-266):
/// strip non-space whitespace after `>` and before `<`, then collapse every
/// whitespace run to its last character. PCRE's `\s` without the `u` flag is
/// the six ASCII whitespace bytes. The templates and every escaped value hold
/// no `<pre>` or `<textarea>`, whose content the reference protects.
fn minify(html: &str) -> String {
    const fn whitespace(byte: u8) -> bool {
        matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r')
    }
    const fn line_space(byte: u8) -> bool {
        whitespace(byte) && byte != b' '
    }
    let bytes = html.as_bytes();
    // `/\>[^\S ]+/s` => `>`
    let mut first = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        first.push(bytes[index]);
        if bytes[index] == b'>' {
            index += 1;
            while index < bytes.len() && line_space(bytes[index]) {
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    // `/[^\S ]+\</s` => `<`
    let mut second = Vec::with_capacity(first.len());
    let mut index = 0;
    while index < first.len() {
        if line_space(first[index]) {
            let start = index;
            while index < first.len() && line_space(first[index]) {
                index += 1;
            }
            if first.get(index) != Some(&b'<') {
                second.extend_from_slice(&first[start..index]);
            }
        } else {
            second.push(first[index]);
            index += 1;
        }
    }
    // `/(\s)+/s` => `\1`
    let mut third = Vec::with_capacity(second.len());
    let mut index = 0;
    while index < second.len() {
        if whitespace(second[index]) {
            while index + 1 < second.len() && whitespace(second[index + 1]) {
                index += 1;
            }
        }
        third.push(second[index]);
        index += 1;
    }
    // Only ASCII bytes were removed, so the result stays valid UTF-8.
    String::from_utf8(third).unwrap_or_default()
}

/// PHP drops the single newline that follows a closing `?>`.
fn swallow_newline(text: &str) -> &str {
    text.strip_prefix("\r\n").or_else(|| text.strip_prefix('\n')).unwrap_or(text)
}

enum Node {
    Text(String),
    Echo(String),
    If(String, Vec<Node>),
    Foreach(String, Vec<Node>),
}

/// Splits the template body into text and the PHP statements it uses.
fn parse(mut rest: &str) -> Result<Vec<Node>> {
    let mut stack: Vec<(Option<(bool, String)>, Vec<Node>)> = vec![(None, Vec::new())];
    while !rest.is_empty() {
        let (text, code, after) = match rest.find("<?php") {
            Some(start) => {
                let end = rest[start..].find("?>").ok_or("unterminated PHP block in the error view")? + start;
                (&rest[..start], Some(rest[start + 5..end].trim()), swallow_newline(&rest[end + 2..]))
            }
            None => (rest, None, ""),
        };
        if !text.is_empty() {
            stack.last_mut().ok_or("error view parse stack")?.1.push(Node::Text(text.to_owned()));
        }
        rest = after;
        let Some(code) = code else { continue };
        if code == "endif;" || code == "endforeach;" {
            let (opened, children) = stack.pop().ok_or("unbalanced error view block")?;
            let (conditional, statement) = opened.ok_or("unbalanced error view block")?;
            if conditional != (code == "endif;") {
                return Err("mismatched error view block".into());
            }
            let node = if conditional { Node::If(statement, children) } else { Node::Foreach(statement, children) };
            stack.last_mut().ok_or("unbalanced error view block")?.1.push(node);
        } else if code.starts_with("if ") && code.ends_with(':') {
            stack.push((Some((true, code.to_owned())), Vec::new()));
        } else if code.starts_with("foreach ") && code.ends_with(':') {
            stack.push((Some((false, code.to_owned())), Vec::new()));
        } else if code.starts_with("echo ") {
            stack.last_mut().ok_or("error view parse stack")?.1.push(Node::Echo(code.to_owned()));
        } else {
            return Err(format!("unsupported statement in the error view: {code}").into());
        }
    }
    match stack.pop() {
        Some((None, nodes)) if stack.is_empty() => Ok(nodes),
        _ => Err("unbalanced error view block".into()),
    }
}

struct Button {
    text: String,
    url: String,
    class: &'static str,
}

/// The variables error.phtml's header computes (error.phtml:5-102).
struct Context {
    url: String,
    title: String,
    kind: String,
    label: String,
    label_class: &'static str,
    message: String,
    simple: bool,
    buttons: Vec<Button>,
    development: bool,
}

impl Context {
    fn new(view: &ErrorView<'_>, host: &Host) -> Self {
        let buttons = view
            .ctas
            .iter()
            .enumerate()
            .map(|(index, cta)| Button {
                text: cta.label.clone(),
                url: cta.url.clone(),
                class: if index == 0 { "bordered-button" } else { "button" },
            })
            .collect();
        let code = view.code;
        // `setParam()` escapes every string parameter (View.php:67-79).
        let mut kind = special_chars(view.kind);
        let mut simple = true;
        let mut label_class = "";
        let mut message = special_chars(view.message);
        let label = match view.kind {
            "proxy_error_override" => {
                kind.clear();
                message = match code {
                    401 => "You must sign in to access this page.",
                    403 => "You are not authorized to access this page.",
                    404 => "The page you are looking for does not exist.",
                    504 => "The server did not respond in time.",
                    501 => "This page is not implemented yet.",
                    500.. => "An unexpected server error occured.",
                    _ => "An unexpected client error occured.",
                }
                .to_owned();
                format!("Error {code}")
            }
            "function_execute_permission_missing" => {
                label_class = "warning";
                "Execution not permitted".to_owned()
            }
            "build_not_ready" => {
                label_class = "warning";
                message = "The page will update after the build completes.".to_owned();
                "Deployment is still building".to_owned()
            }
            "build_failed" => {
                label_class = "error";
                message = "An error occurred during the build process.".to_owned();
                "Deployment build failed".to_owned()
            }
            "rule_not_found" => {
                message = "This page is empty, but you can make it yours.".to_owned();
                "Nothing is here yet".to_owned()
            }
            "deployment_not_found" => {
                message = "This page is empty, activate a deployment to make it live.".to_owned();
                "No active deployments".to_owned()
            }
            "build_canceled" => {
                message = "This build was canceled and won't be deployed.".to_owned();
                "Deployment build canceled".to_owned()
            }
            "general_route_not_found" => {
                message = "The page you're looking for doesn't exist.".to_owned();
                "Page not found".to_owned()
            }
            _ => {
                simple = false;
                format!("Error {code}")
            }
        };
        Self {
            url: host.url(),
            title: special_chars(view.title),
            kind,
            label,
            label_class,
            message,
            simple,
            buttons,
            development: view.development,
        }
    }

    fn emit(&self, nodes: &[Node], button: Option<&Button>, output: &mut String) -> Result<()> {
        for node in nodes {
            match node {
                Node::Text(text) => output.push_str(text),
                Node::Echo(code) => output.push_str(&self.echo(code, button)?),
                Node::If(condition, children) => {
                    if self.condition(condition)? {
                        self.emit(children, button, output)?;
                    }
                }
                Node::Foreach(statement, children) => match statement.as_str() {
                    "foreach ($buttons as $button):" => {
                        for item in &self.buttons {
                            self.emit(children, Some(item), output)?;
                        }
                    }
                    // The trace of a PHP exception; this runtime has none to show.
                    "foreach ($trace as $index => $traceItem):" => (),
                    _ => return Err(format!("unsupported loop in the error view: {statement}").into()),
                },
            }
        }
        Ok(())
    }

    fn condition(&self, condition: &str) -> Result<bool> {
        match condition {
            "if (!empty($type)):" => Ok(!self.kind.is_empty()),
            "if (!empty($buttons)):" => Ok(!self.buttons.is_empty()),
            "if ($development) :" => Ok(self.development),
            _ => Err(format!("unsupported condition in the error view: {condition}").into()),
        }
    }

    fn echo(&self, code: &str, button: Option<&Button>) -> Result<String> {
        let button = || button.ok_or_else(|| worker::Error::from("button echoed outside its loop"));
        Ok(match code {
            "echo $url;" => self.url.clone(),
            "echo $this->print($title);" => self.title.clone(),
            "echo $isSimpleMessage ? 'large-error' : 'small-error'" => {
                (if self.simple { "large-error" } else { "small-error" }).to_owned()
            }
            "echo $this->print($labelClass);" => self.label_class.to_owned(),
            "echo $this->print($label);" => self.label.clone(),
            "echo $this->print($message);" => self.message.clone(),
            "echo $this->print($type);" => self.kind.clone(),
            "echo htmlspecialchars($button['url']);" => special_chars(&button()?.url),
            "echo htmlspecialchars($button['class']);" => special_chars(button()?.class),
            "echo htmlspecialchars($button['text']);" => special_chars(&button()?.text),
            "echo count($buttons) === 0 ? 'bordered-button' : 'button'" => {
                (if self.buttons.is_empty() { "bordered-button" } else { "button" }).to_owned()
            }
            _ => return Err(format!("unsupported echo in the error view: {code}").into()),
        })
    }
}

/// PHP `htmlspecialchars()` with `ENT_QUOTES`, the flags `setParam()` passes
/// and the default `htmlspecialchars()` call in the template shares for these
/// five characters.
fn special_chars(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#039;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    fn digest(page: &str) -> (usize, String) {
        (page.len(), format!("{:x}", Sha256::digest(page.as_bytes())))
    }

    fn host(development: bool) -> Host {
        Host { https: false, development, console_hostname: "console.example.test".to_owned() }
    }

    // The expected lengths and digests come from rendering the frozen
    // templates through the reference `Utopia\Http\View` with PHP 8.5; the
    // 404 page and the first bytes of the development page also equal pages
    // the A/B reference answered.

    #[test]
    fn not_found_page_matches_the_reference_render() {
        assert_eq!(
            digest(&not_found_page()),
            (3384, "8afc7dba48ce1f14b5c57c167843e94334056d38bc45d57d1222200adb426284".to_owned())
        );
    }

    #[test]
    fn development_argument_error_matches_the_reference_render() {
        let view = ErrorView {
            title: "Appwrite - Error",
            kind: "general_argument_invalid",
            code: 400,
            message: "Path must be relative to the site root",
            ctas: &[],
            development: true,
        };
        assert_eq!(
            digest(&render(&view, &host(true)).unwrap()),
            (9149, "26d865a50462cab2c26d32d359f411bc7656e73d8b02ec82051e2d8eac6221d6".to_owned())
        );
    }

    #[test]
    fn production_page_escapes_parameters_and_buttons_like_the_reference() {
        let ctas = [Cta {
            label: "View settings".to_owned(),
            url: "http://console.example.test/projects/p/functions/f/settings?x='y'&z".to_owned(),
        }];
        let view = ErrorView {
            title: "Projet A - Error",
            kind: "function_execute_permission_missing",
            code: 401,
            message: "To execute function using domain, execute permissions must include \"any\" or \"guests\".",
            ctas: &ctas,
            development: false,
        };
        assert_eq!(
            digest(&render(&view, &host(false)).unwrap()),
            (9149, "cb0f6240a468bb64518ff960c8c27406f5a74fc25adaf4f6f18b56c3cb88476a".to_owned())
        );
    }

    #[test]
    fn proxy_error_override_matches_the_reference_render() {
        let view = ErrorView {
            title: "parity-proxy-a - Error",
            kind: "proxy_error_override",
            code: 500,
            message: "",
            ctas: &[],
            development: false,
        };
        assert_eq!(
            digest(&render(&view, &host(true)).unwrap()),
            (8797, "2dd63476b917b90527a425e0bda0ec65456d89e2eb67c0da13bdeed6d4186c06".to_owned())
        );
    }

    #[test]
    fn development_build_page_with_two_buttons_matches_the_reference_render() {
        let ctas = [
            Cta { label: "Reload".to_owned(), url: "/".to_owned() },
            Cta {
                label: "View logs".to_owned(),
                url: "http://127.0.0.1:18080/console/projects/p/sites/s/deployments/d".to_owned(),
            },
        ];
        let view = ErrorView {
            title: "Appwrite - Error",
            kind: "build_not_ready",
            code: 400,
            message: "Deployment is still building",
            ctas: &ctas,
            development: true,
        };
        assert_eq!(
            digest(&render(&view, &host(true)).unwrap()),
            (9358, "5b8a6958f674bbee035e9627782ff94bcc4a063bf29322d50de888701593a901".to_owned())
        );
    }

    #[test]
    fn https_rule_page_matches_the_reference_render() {
        let ctas = [Cta { label: "Start with this domain".to_owned(), url: "https://console.example.test".to_owned() }];
        let view = ErrorView {
            title: "Appwrite - Error",
            kind: "rule_not_found",
            code: 404,
            message: "This domain is not connected to any Appwrite resources. Visit domains tab under function/site settings to configure it.",
            ctas: &ctas,
            development: false,
        };
        let host = Host { https: true, development: false, console_hostname: "console.example.test".to_owned() };
        assert_eq!(
            digest(&render(&view, &host).unwrap()),
            (9016, "cbfc44ac175203b8878cfecf3bd3f28d16b2cc3f6976145a7c9fbb602fbef1d8".to_owned())
        );
    }
}
