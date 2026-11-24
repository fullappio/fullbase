//! Runnable proof for the legacy `X-Appwrite-Response-Format` negotiation.
//!
//! Compiles `crates/fullboard/worker/src/compat.rs` as a standalone test harness, so the
//! negotiation and every migration it ports run without a Worker bundle, a D1 database or the
//! `worker` runtime — and without waiting for the rest of the crate to compile.
//!
//! Run it with `crates/fullboard/migration/fixtures/compat-proof.sh`. The required matrix:
//!
//! - a request for `1.3.0` (V16) keeps the 1.3 deployment/execution/variable shapes;
//! - a request for `1.9.5` (V27) keeps `execution.functionId` and the flattened migration;
//! - a request for `2.7.2` (V30) only drops the `ldap` auth method;
//! - an absent header leaves every model exactly as the current API returns it;
//! - a header newer than the server adds `X-Appwrite-Warning`;
//! - an unknown version applies no filter and still warns, as `version_compare` does.

#[path = "../../worker/src/compat.rs"]
mod compat;

use compat::{Context, Plan, ResponseFilter, shape_request, shape_response};
use serde_json::{Map, Value, json};

const SERVER: &str = "2.7.2";

fn plan(header: Option<&str>) -> Plan {
    Plan::negotiate(header, None, SERVER)
}

fn shape(header: &str, model: &str, value: Value) -> Value {
    let mut value = value;
    shape_response(&plan(Some(header)), model, &mut value, &Context::default());
    value
}

fn request(header: &str, action: &str, params: Value) -> Map<String, Value> {
    let mut params = params.as_object().cloned().unwrap_or_default();
    shape_request(&plan(Some(header)), action, &mut params, &Context::default()).expect("request filter");
    params
}

#[test]
fn proof_absent_header_preserves_the_current_shape() {
    let plan = plan(None);
    assert!(!plan.shapes_response());
    assert!(!plan.shapes_request());
    assert!(plan.warning.is_none());

    let execution = json!({"$id": "e", "resourceId": "f", "resourceType": "functions", "logs": "out"});
    let mut untouched = execution.clone();
    shape_response(&plan, "execution", &mut untouched, &Context::default());
    assert_eq!(untouched, execution);

    let params = json!({"data": "payload", "queries": ["equal(\"name\",\"Ada\")"]});
    let mut untouched = params.as_object().cloned().expect("object");
    shape_request(&plan, "functions.createExecution", &mut untouched, &Context::default()).expect("no filter");
    assert_eq!(Value::Object(untouched), params);
}

#[test]
fn proof_v16_restores_the_1_3_deployment_and_execution() {
    assert_eq!(
        plan(Some("1.3.0")).response_filters,
        vec![
            ResponseFilter::V30,
            ResponseFilter::V29,
            ResponseFilter::V28,
            ResponseFilter::V27,
            ResponseFilter::V26,
            ResponseFilter::V25,
            ResponseFilter::V24,
            ResponseFilter::V23,
            ResponseFilter::V22,
            ResponseFilter::V21,
            ResponseFilter::V20,
            ResponseFilter::V19,
            ResponseFilter::V18,
            ResponseFilter::V17,
            ResponseFilter::V16,
        ]
    );

    let deployment = shape(
        "1.3.0",
        "deployment",
        json!({"$id": "d", "buildLogs": "log", "buildSize": 7, "sourceSize": 100, "size": 0}),
    );
    assert_eq!(deployment["buildStdout"], json!("log"));
    assert_eq!(deployment["buildStderr"], json!(""));
    // V19 renames sourceSize to size; V16 then adds buildSize to it.
    assert_eq!(deployment["size"], json!(107));
    assert!(deployment.get("buildLogs").is_none());
    assert!(deployment.get("sourceSize").is_none());

    let execution = shape(
        "1.3.0",
        "execution",
        json!({
            "$id": "e", "responseStatusCode": 200, "responseBody": "body", "logs": "out", "errors": "err"
        }),
    );
    assert_eq!(execution["statusCode"], json!(200));
    assert_eq!(execution["response"], json!("body"));
    assert_eq!(execution["stdout"], json!("out"));
    assert_eq!(execution["stderr"], json!("err"));

    let params = request("1.3.0", "functions.createExecution", json!({"data": "payload"}));
    assert_eq!(params["body"], json!("payload"));
    assert!(params.get("data").is_none());

    let params = request("1.3.0", "functions.create", json!({"runtime": "node-22"}));
    assert_eq!(params["commands"], json!("npm install"));
}

#[test]
fn proof_v27_restores_the_1_9_5_execution_and_migration() {
    assert_eq!(
        plan(Some("1.9.5")).response_filters,
        vec![ResponseFilter::V30, ResponseFilter::V29, ResponseFilter::V28, ResponseFilter::V27]
    );

    let execution = shape(
        "1.9.5",
        "execution",
        json!({"$id": "e", "resourceId": "function", "resourceType": "functions", "status": "completed"}),
    );
    assert_eq!(execution, json!({"$id": "e", "functionId": "function", "status": "completed"}));

    let migration = shape(
        "1.9.5",
        "migration",
        json!({
            "$id": "m", "resourceId": "collection", "parentResourceId": "database",
            "parentResourceType": "databases", "resourceInternalId": "1"
        }),
    );
    assert_eq!(migration, json!({"$id": "m", "resourceId": "database:collection", "resourceType": "databases"}));

    let params = request("1.9.5", "migrations.createCSVImport", json!({"resourceId": "database:collection"}));
    assert_eq!(params["databaseId"], json!("database"));
    assert_eq!(params["collectionId"], json!("collection"));
    assert!(params.get("resourceId").is_none());

    // V24's id/scope defaults: the bound is `< 1.9.3`.
    let params = request("1.9.2", "project.createStandardKey", json!({"name": "Key"}));
    assert_eq!(params["keyId"], json!("unique()"));
    assert_eq!(params["scopes"], json!([]));

    let params = request("1.9.5", "users.createJWT", json!({"sessionId": "recent"}));
    assert_eq!(params["sessionId"], json!("recent()"));

    // V22's transport rename: the bound is `< 1.9.1`.
    let params = request("1.9.0", "webhooks.create", json!({"security": true, "httpUser": "user", "httpPass": "pass"}));
    assert_eq!(params["tls"], json!(true));
    assert_eq!(params["authUsername"], json!("user"));
    assert_eq!(params["authPassword"], json!("pass"));
}

#[test]
fn proof_v30_drops_only_ldap() {
    assert_eq!(plan(Some(SERVER)).response_filters, vec![ResponseFilter::V30]);

    let project = shape(
        SERVER,
        "project",
        json!({
            "$id": "p",
            "authMethods": [
                {"$id": "email-password", "enabled": true},
                {"$id": "passkey", "enabled": true},
                {"$id": "ldap", "enabled": true}
            ],
            "services": [{"$id": "account", "enabled": true}]
        }),
    );
    assert_eq!(
        project["authMethods"],
        json!([
            {"$id": "email-password", "enabled": true},
            {"$id": "passkey", "enabled": true}
        ])
    );
    // V30 is the only current bound: services and other current fields are untouched.
    assert_eq!(project["services"], json!([{"$id": "account", "enabled": true}]));
}

#[test]
fn proof_newer_header_warns() {
    let plan = plan(Some("2.8.0"));
    assert_eq!(
        plan.warning.as_deref(),
        Some(
            "The current SDK is built for Appwrite 2.8.0. However, the current Appwrite server version is 2.7.2. \
             Please downgrade your SDK to match the Appwrite version: https://appwrite.io/docs/sdks"
        )
    );
    // `version_compare("2.8.0", "2.8.0", "<")` is false: the newer SDK sees the current shape.
    assert!(plan.response_filters.is_empty());
    assert!(!plan.unknown);

    let project = shape("2.8.0", "project", json!({"$id": "p", "authMethods": [{"$id": "ldap"}]}));
    assert_eq!(project["authMethods"], json!([{"$id": "ldap"}]));
}

#[test]
fn proof_unknown_version_applies_no_filter_and_warns() {
    for value in ["beta", "1.9.x", "latest"] {
        let plan = plan(Some(value));
        assert!(plan.unknown, "{value} is not a version");
        assert!(plan.response_filters.is_empty(), "{value} selects no response filter");
        assert!(plan.request_filters.is_empty(), "{value} selects no request filter");
        assert!(plan.warning.is_some(), "{value} still warns");
    }

    let execution = shape("beta", "execution", json!({"$id": "e", "resourceId": "f", "resourceType": "functions"}));
    assert_eq!(execution, json!({"$id": "e", "resourceId": "f", "resourceType": "functions"}));
}

#[test]
fn proof_v24_v26_and_v21_legacy_shapes() {
    let context = Context { ephemeral_project_id: Some("project"), ..Context::default() };
    let mut key = json!({"$id": "k", "name": "Key", "expire": "later", "sdks": [], "secret": "ephemeral_jwt"});
    shape_response(&plan(Some("1.9.2")), "ephemeralKey", &mut key, &context);
    assert_eq!(key, json!({"projectId": "project", "jwt": "ephemeral_jwt"}));

    let project = shape(
        "1.9.4",
        "project",
        json!({
            "$id": "p",
            "authMethods": [{"$id": "email-password", "enabled": true}, {"$id": "ldap", "enabled": true}],
            "services": [{"$id": "account", "enabled": true}],
            "protocols": [{"$id": "rest", "enabled": true}],
            "smtpReplyToEmail": "reply@example.com",
            "smtpReplyToName": "Reply"
        }),
    );
    assert_eq!(project["authEmailPassword"], json!(true));
    assert!(project.get("authLDAP").is_none(), "V30 removed ldap before V26 expanded the methods");
    assert_eq!(project["serviceStatusForAccount"], json!(true));
    assert_eq!(project["protocolStatusForRest"], json!(true));
    assert_eq!(project["authLimit"], json!(0));
    assert_eq!(project["authDuration"], json!(31_536_000));
    assert_eq!(project["authInvalidateSessions"], json!(true));
    assert!(project.get("authMethods").is_none());
    // V23's SMTP rename only runs below 1.9.2, so a 1.9.4 client keeps the new name.
    assert_eq!(project["smtpReplyToEmail"], json!("reply@example.com"));

    let project = shape(
        "1.9.1",
        "project",
        json!({"$id": "p", "smtpReplyToEmail": "reply@example.com", "smtpReplyToName": "Reply"}),
    );
    assert_eq!(project["smtpReplyTo"], json!("reply@example.com"));
    assert!(project.get("smtpReplyToName").is_none());

    let platform = shape(
        "1.8.5",
        "platformAndroid",
        json!({"$id": "p", "name": "Android", "type": "android", "applicationId": "com.example"}),
    );
    assert_eq!(platform["key"], json!("com.example"));
    assert_eq!(platform["store"], json!(""));
    assert_eq!(platform["hostname"], json!(""));

    let document =
        shape("1.8.5", "document", json!({"$id": "d", "$sequence": "42", "relation": {"$id": "r", "$sequence": "7"}}));
    assert_eq!(document["$sequence"], json!(42));
    assert_eq!(document["relation"]["$sequence"], json!(7));
}

#[test]
fn proof_request_defaults_from_the_report() {
    // R4's hot spots: id defaults, the variable secret, the download type, template and policy renames.
    assert_eq!(request("1.9.3", "functions.createVariable", json!({}))["variableId"], json!("unique()"));
    assert_eq!(request("1.6.5", "project.createVariable", json!({"secret": true}))["secret"], json!(false));
    assert_eq!(request("1.6.5", "functions.getDeploymentDownload", json!({}))["type"], json!("output"));
    assert_eq!(
        request("1.9.1", "project.updateEmailTemplate", json!({"type": "verification"}))["templateId"],
        json!("verification")
    );
    assert_eq!(request("1.9.1", "project.updateUserLimitPolicy", json!({"limit": 0}))["total"], Value::Null);
    assert_eq!(
        request("1.8.5", "project.createAndroidPlatform", json!({"key": "com.example"}))["applicationId"],
        json!("com.example")
    );
    assert_eq!(request("1.8.5", "project.createKey", json!({}))["keyId"], json!("unique()"));
    assert_eq!(request("1.9.4", "projects.create", json!({"name": "P", "description": "d"}))["name"], json!("P"));
}
