mod candidate;
mod collections;
mod compute;
mod compute_archives;
mod compute_bundles;
#[path = "../../compute_models.rs"]
mod compute_models;
mod databases;
mod devices;
mod graphql_registry;
mod local_wrangler;
mod loopback_http;
mod messaging;
mod oauth2_provider_proof;
mod oidc_mock;
mod ops;
mod parity_http;
mod parity_realtime;
mod passkey_challenges;
mod presences;
mod project_secrets;
mod projects;
mod proxy_edge_proof;
mod records;
mod rules;
mod runtime_contracts;
mod services;
mod site_assets;
mod site_logs;
#[path = "../../site_paths.rs"]
mod site_paths;
mod storage;
mod teams;
mod transactions;
mod users;
mod webauthn_fixture;
#[path = "../../worker_bundle.rs"]
mod worker_bundle;

use std::collections::BTreeMap;
use std::error::Error;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use regex::Regex;
use serde::Serialize;

const REFERENCE: &str = "f5ceb0b92ad128b13f81110b85f63d044d426654";
const NTP_ACTION: &str = "src/Appwrite/Platform/Modules/Health/Http/Health/Time/Get.php";
const DATABASE_LIST_ACTION: &str = "src/Appwrite/Platform/Modules/Databases/Http/Databases/XList.php";
const TABLES_LIST_ACTION: &str = "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/XList.php";
const DOCUMENTS_LIST_ACTION: &str = "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/XList.php";
const VECTORS_LIST_ACTION: &str = "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/XList.php";
const TYPED_COLLECTION_READ_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Indexes/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Indexes/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Indexes/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Indexes/XList.php",
];
const VERSION_ACTION: &str = "src/Appwrite/Platform/Modules/Health/Http/Health/Version/Get.php";
const SCHEMA_LIST_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Attributes/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Indexes/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Columns/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Indexes/XList.php",
];
const RECORD_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Queries/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Queries/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Queries/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Get.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/XList.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Queries/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Delete.php",
];
const RECORD_WRITE_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Update.php",
];
const RECORD_UPSERT_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Upsert.php",
];
const RECORD_NUMERIC_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Attribute/Increment.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Attribute/Decrement.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Column/Increment.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Column/Decrement.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Attribute/Increment.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Attribute/Decrement.php",
];
const RECORD_QUERY_MUTATION_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Bulk/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Bulk/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Bulk/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Bulk/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Bulk/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Bulk/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Bulk/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Bulk/Delete.php",
];
const RECORD_BATCH_UPSERT_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Documents/Bulk/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Rows/Bulk/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Documents/Bulk/Upsert.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Documents/Bulk/Upsert.php",
];
const CATALOG_WRITE_ACTIONS: &[&str] = &[
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Collections/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Collections/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Delete.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Create.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Update.php",
    "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Delete.php",
];

fn transaction_action(source: &str) -> bool {
    source
        .strip_prefix("src/Appwrite/Platform/Modules/Databases/Http/")
        .and_then(|path| path.split_once("/Transactions/"))
        .is_some_and(|(family, action)| {
            matches!(family, "Databases" | "TablesDB" | "DocumentsDB" | "VectorsDB")
                && matches!(
                    action,
                    "Create.php" | "XList.php" | "Get.php" | "Update.php" | "Delete.php" | "Operations/Create.php"
                )
        })
}

fn schema_write_action(source: &str) -> bool {
    let Some(path) = source.strip_prefix("src/Appwrite/Platform/Modules/Databases/Http/") else {
        return false;
    };
    let path = path.strip_prefix("Databases/Collections/").or_else(|| path.strip_prefix("TablesDB/Tables/"));
    let Some(path) = path else {
        return false;
    };
    if matches!(path, "Indexes/Create.php" | "Indexes/Delete.php" | "Attributes/Delete.php" | "Columns/Delete.php") {
        return true;
    }
    let typed = path.strip_prefix("Attributes/").or_else(|| path.strip_prefix("Columns/"));
    matches!(
        typed.and_then(|path| path.split_once('/')),
        Some((
            "String"
                | "Varchar"
                | "Text"
                | "Mediumtext"
                | "Longtext"
                | "Integer"
                | "BigInt"
                | "Float"
                | "Boolean"
                | "Datetime"
                | "Email"
                | "Enum"
                | "IP"
                | "URL",
            "Create.php" | "Update.php"
        ))
    )
}

fn storage_action(source: &str) -> bool {
    matches!(
        source.strip_prefix("src/Appwrite/Platform/Modules/Storage/Http/Buckets/"),
        Some(
            "Create.php"
                | "Update.php"
                | "Get.php"
                | "XList.php"
                | "Delete.php"
                | "Files/Create.php"
                | "Files/Get.php"
                | "Files/XList.php"
                | "Files/Update.php"
                | "Files/Delete.php"
                | "Files/Download/Get.php"
                | "Files/View/Get.php"
                | "Files/Preview/Get.php"
        )
    )
}

fn file_token_action(source: &str) -> bool {
    matches!(
        source.strip_prefix("src/Appwrite/Platform/Modules/Tokens/Http/Tokens/"),
        Some("Get.php" | "Update.php" | "Delete.php" | "Buckets/Files/Create.php" | "Buckets/Files/XList.php")
    )
}

fn identity_target(source: &str) -> Option<&'static str> {
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Teams/Http/") {
        return match action {
            "Teams/Create.php"
            | "Teams/Get.php"
            | "Teams/XList.php"
            | "Teams/Delete.php"
            | "Teams/Name/Update.php"
            | "Preferences/Get.php"
            | "Preferences/Update.php" => Some("crates/fullboard/worker/src/teams.rs"),
            "Memberships/Create.php"
            | "Memberships/Get.php"
            | "Memberships/XList.php"
            | "Memberships/Update.php"
            | "Memberships/Delete.php" => Some("crates/fullboard/worker/src/teams/memberships.rs"),
            "Memberships/Status/Update.php" => Some("crates/fullboard/worker/src/teams/memberships/invitation.rs"),
            _ => None,
        };
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Users/Http/Users/") {
        return match action {
            "Create.php"
            | "Argon2/Create.php"
            | "Bcrypt/Create.php"
            | "MD5/Create.php"
            | "SHA/Create.php"
            | "PHPass/Create.php"
            | "Scrypt/Create.php"
            | "Scrypt/Modified/Create.php" => Some("crates/fullboard/worker/src/account/users/create.rs"),
            "Get.php" | "XList.php" | "Delete.php" | "Prefs/Get.php" => {
                Some("crates/fullboard/worker/src/account/users.rs")
            }
            "Email/Update.php" | "Password/Update.php" | "Phone/Update.php" => {
                Some("crates/fullboard/worker/src/account/users/security.rs")
            }
            "Name/Update.php"
            | "Labels/Update.php"
            | "Status/Update.php"
            | "Prefs/Update.php"
            | "Impersonator/Update.php"
            | "Verification/Update.php"
            | "Verification/Phone/Update.php" => Some("crates/fullboard/worker/src/account/users/update.rs"),
            "Sessions/Create.php" | "Sessions/XList.php" | "Sessions/Delete.php" | "Sessions/Bulk/Delete.php" => {
                Some("crates/fullboard/worker/src/account/user_sessions.rs")
            }
            "JWTs/Create.php" => Some("crates/fullboard/worker/src/account/jwts.rs"),
            "Identities/XList.php" | "Identities/Delete.php" => {
                Some("crates/fullboard/worker/src/account/identities.rs")
            }
            "Tokens/Create.php" => Some("crates/fullboard/worker/src/account/users/token.rs"),
            "MFA/Challenges/Get.php" => Some("crates/fullboard/worker/src/account/mfa/challenges.rs"),
            "MFA/Factors/XList.php" => Some("crates/fullboard/worker/src/account/mfa/factors.rs"),
            "MFA/Authenticators/Delete.php"
            | "MFA/Update.php"
            | "MFA/RecoveryCodes/Create.php"
            | "MFA/RecoveryCodes/Get.php"
            | "MFA/RecoveryCodes/Update.php" => Some("crates/fullboard/worker/src/account/users/mfa.rs"),
            "Passkeys/Delete.php" | "Passkeys/Get.php" | "Passkeys/Update.php" | "Passkeys/XList.php" => {
                Some("crates/fullboard/worker/src/account/users/passkeys.rs")
            }
            "Memberships/XList.php" => Some("crates/fullboard/worker/src/teams/memberships.rs"),
            _ => None,
        };
    }
    match source.strip_prefix("src/Appwrite/Platform/Modules/Account/Http/Account/")? {
        path if path.starts_with("Passkeys/") || path.starts_with("Tokens/Passkey/") => {
            Some("crates/fullboard/worker/src/account/passkeys.rs")
        }
        "Devices/Create.php" | "Devices/Get.php" | "Devices/Delete.php" | "Devices/Sessions/Update.php" => {
            Some("crates/fullboard/worker/src/account/devices.rs")
        }
        "Identities/XList.php" | "Identities/Delete.php" => Some("crates/fullboard/worker/src/account/identities.rs"),
        "Delete.php" | "Status/Update.php" => Some("crates/fullboard/worker/src/account/lifecycle.rs"),
        "Password/Update.php" => Some("crates/fullboard/worker/src/account/password_change.rs"),
        "Name/Update.php" | "Email/Update.php" | "Phone/Update.php" => {
            Some("crates/fullboard/worker/src/account/contact.rs")
        }
        "Recovery/Create.php"
        | "Recovery/Update.php"
        | "Recovery/OTP/Create.php"
        | "Recovery/OTP/Update.php"
        | "Verifications/Email/Create.php"
        | "Verifications/Email/Update.php"
        | "Verifications/Email/OTP/Create.php"
        | "Verifications/Email/OTP/Update.php" => Some("crates/fullboard/worker/src/account/email_tokens.rs"),
        "Tokens/Email/Create.php"
        | "Tokens/MagicURL/Create.php"
        | "Sessions/MagicURL/Update.php"
        | "Sessions/Token/Create.php" => Some("crates/fullboard/worker/src/account/authenticate/login_tokens.rs"),
        "Memberships/XList.php" => Some("crates/fullboard/worker/src/teams/memberships.rs"),
        "JWTs/Create.php" => Some("crates/fullboard/worker/src/account/jwts.rs"),
        "Create.php" | "Sessions/Email/Create.php" | "Sessions/Anonymous/Create.php" => {
            Some("crates/fullboard/worker/src/account/authenticate.rs")
        }
        "Sessions/Get.php"
        | "Sessions/XList.php"
        | "Sessions/Update.php"
        | "Sessions/Delete.php"
        | "Sessions/Bulk/Delete.php" => Some("crates/fullboard/worker/src/account/sessions.rs"),
        "MFA/Challenges/Create.php" | "MFA/Challenges/Update.php" => {
            Some("crates/fullboard/worker/src/account/mfa/challenges.rs")
        }
        "MFA/Update.php"
        | "MFA/Factors/XList.php"
        | "MFA/Authenticators/Create.php"
        | "MFA/Authenticators/Update.php"
        | "MFA/Authenticators/Delete.php"
        | "MFA/RecoveryCodes/Create.php"
        | "MFA/RecoveryCodes/Get.php"
        | "MFA/RecoveryCodes/Update.php" => Some("crates/fullboard/worker/src/account/mfa/factors.rs"),
        _ => None,
    }
}

fn port_target(source: &str) -> Option<&'static str> {
    match source {
        "src/Appwrite/Utopia/Response/Model/Topic.php" => {
            return Some("crates/fullboard/worker/migrations/0066_messaging_topics.sql");
        }
        "src/Appwrite/Utopia/Response/Model/Subscriber.php" => {
            return Some("crates/fullboard/worker/migrations/0066_messaging_topics.sql");
        }
        "src/Appwrite/Utopia/Response/Model/Target.php" => {
            return Some("crates/fullboard/worker/migrations/0067_messaging_target_sessions.sql");
        }
        "src/Appwrite/Utopia/Response/Model/Provider.php" => {
            return Some("crates/fullboard/worker/src/messaging/providers.rs");
        }
        "src/Appwrite/Utopia/Response/Model/Message.php" => {
            return Some("crates/fullboard/worker/src/messaging/messages.rs");
        }
        "src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Push/Get.php" => {
            return Some("crates/fullboard/worker/src/storage/push.rs");
        }
        "src/Appwrite/Messaging/Adapter/Push/Appwrite.php" => {
            return Some("crates/fullboard/worker/src/messaging/dispatch/mqtt.rs");
        }
        "bin/mqtt" => return Some("crates/fullboard/worker/src/mqtt/tcp.rs"),
        "app/mqtt.php" => return Some("crates/fullboard/worker/src/mqtt.rs"),
        "packages/mqtt/src/Adapter/Swoole/WebSocket.php" => {
            return Some("crates/fullboard/worker/src/mqtt/tcp/websocket.rs");
        }
        "app/init/mqtt/connection.php" => return Some("crates/fullboard/worker/src/mqtt/auth.rs"),
        "src/Appwrite/Mqtt/Handler.php" => return Some("crates/fullboard/worker/src/mqtt.rs"),
        "src/Appwrite/Mqtt/Event/Handler.php" => {
            return Some("crates/fullboard/worker/src/mqtt/subscriptions.rs");
        }
        "packages/mqtt/src/Packet/Specs/V5.php" => {
            return Some("crates/fullboard/worker/src/mqtt/packet.rs");
        }
        "src/Appwrite/Utopia/Database/Validator/Queries/Targets.php" => {
            return Some("crates/fullboard/worker/src/database_queries.rs");
        }
        "src/Appwrite/Utopia/Database/Validator/Queries/Topics.php"
        | "src/Appwrite/Utopia/Database/Validator/Queries/Providers.php"
        | "src/Appwrite/Utopia/Database/Validator/Queries/Messages.php" => {
            return Some("crates/fullboard/worker/src/database_queries.rs");
        }
        "src/Appwrite/Utopia/Database/Validator/Queries/Subscribers.php" => {
            return Some("crates/fullboard/worker/src/database_queries.rs");
        }
        _ => (),
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Messaging/Http/Messages/") {
        return match action {
            "Get.php" | "XList.php" | "Targets/XList.php" => Some("crates/fullboard/worker/src/messaging/messages.rs"),
            "Action.php" | "Delete.php" | "Email/Create.php" | "Email/Update.php" | "Sms/Create.php"
            | "Sms/Update.php" | "Push/Create.php" | "Push/Update.php" => {
                Some("crates/fullboard/worker/src/messaging/messages/writes.rs")
            }
            _ => None,
        };
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Messaging/Http/Providers/") {
        return match action.rsplit_once('/') {
            None if matches!(action, "Get.php" | "XList.php" | "Delete.php") => {
                Some("crates/fullboard/worker/src/messaging/providers.rs")
            }
            Some(("Smtp", "Create.php" | "Update.php")) => {
                Some("crates/fullboard/worker/src/messaging/providers/smtp.rs")
            }
            Some((
                "Apns" | "Appwrite" | "Bird/Email" | "Bird/Sms" | "Fcm" | "Mailgun" | "Msg91" | "Resend" | "Sendgrid"
                | "Ses" | "Telesign" | "Textmagic" | "Twilio" | "Vonage",
                "Create.php" | "Update.php",
            )) => Some("crates/fullboard/worker/src/messaging/providers/settings.rs"),
            _ => None,
        };
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Users/Http/Users/Targets/") {
        return match action {
            "Get.php" | "XList.php" => Some("crates/fullboard/worker/src/messaging/targets.rs"),
            "Create.php" | "Update.php" | "Delete.php" => {
                Some("crates/fullboard/worker/src/messaging/targets/writes.rs")
            }
            _ => None,
        };
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Account/Http/Account/Targets/Push/") {
        return match action {
            "Create.php" => Some("crates/fullboard/worker/src/messaging/targets/writes/registration.rs"),
            "Update.php" | "Delete.php" => Some("crates/fullboard/worker/src/messaging/targets/writes.rs"),
            _ => None,
        };
    }
    if let Some(action) = source.strip_prefix("src/Appwrite/Platform/Modules/Messaging/Http/Topics/") {
        return match action {
            "Create.php" | "Get.php" | "Update.php" | "Delete.php" | "XList.php" => {
                Some("crates/fullboard/worker/src/messaging/topics.rs")
            }
            "Subscribers/Create.php" | "Subscribers/Get.php" | "Subscribers/Delete.php" | "Subscribers/XList.php" => {
                Some("crates/fullboard/worker/src/messaging/subscribers.rs")
            }
            _ => None,
        };
    }
    match source {
        "app/config/oAuthProviders.php" => Some("crates/fullboard/worker/build/console/oauth.rs"),
        "src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/IdToken/Create.php" => {
            Some("crates/fullboard/worker/src/account/authenticate/native_oidc.rs")
        }
        "src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Callback/Get.php"
        | "src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Callback/Create.php" => {
            Some("crates/fullboard/worker/src/account/oauth2.rs")
        }
        "src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Get.php"
        | "src/Appwrite/Platform/Modules/Account/Http/Account/Tokens/OAuth2/Get.php" => {
            Some("crates/fullboard/worker/src/account/oauth2/start.rs")
        }
        "src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/OAuth2/Redirect/Get.php" => {
            Some("crates/fullboard/worker/src/account/oauth2/complete.rs")
        }
        "src/Appwrite/Auth/OAuth2/PKCE.php" => Some("crates/fullboard/worker/src/account/oauth2/pkce.rs"),
        "src/Appwrite/Auth/OAuth2/Appwrite.php"
        | "src/Appwrite/Auth/OAuth2/Bird.php"
        | "src/Appwrite/Auth/OAuth2/Cloudflare.php"
        | "src/Appwrite/Auth/OAuth2/Etsy.php"
        | "src/Appwrite/Auth/OAuth2/Kick.php"
        | "src/Appwrite/Auth/OAuth2/Line.php"
        | "src/Appwrite/Auth/OAuth2/Linear.php"
        | "src/Appwrite/Auth/OAuth2/Railway.php"
        | "src/Appwrite/Auth/OAuth2/Resend.php"
        | "src/Appwrite/Auth/OAuth2/Roblox.php"
        | "src/Appwrite/Auth/OAuth2/Vercel.php"
        | "src/Appwrite/Auth/OAuth2/VK.php"
        | "src/Appwrite/Auth/OAuth2/X.php" => {
            Some("crates/fullboard/worker/src/account/oauth2/complete/provider/pkce_profile.rs")
        }
        "src/Appwrite/Auth/OAuth2/Amazon.php"
        | "src/Appwrite/Auth/OAuth2/Apple.php"
        | "src/Appwrite/Auth/OAuth2/Atlassian.php"
        | "src/Appwrite/Auth/OAuth2/Dropbox.php"
        | "src/Appwrite/Auth/OAuth2/Figma.php"
        | "src/Appwrite/Auth/OAuth2/Notion.php"
        | "src/Appwrite/Auth/OAuth2/Facebook.php"
        | "src/Appwrite/Auth/OAuth2/HuggingFace.php"
        | "src/Appwrite/Auth/OAuth2/Naver.php"
        | "src/Appwrite/Auth/OAuth2/Strava.php"
        | "src/Appwrite/Auth/OAuth2/WordPress.php"
        | "src/Appwrite/Auth/OAuth2/Zoom.php"
        | "src/Appwrite/Auth/OAuth2/Autodesk.php"
        | "src/Appwrite/Auth/OAuth2/Bitly.php"
        | "src/Appwrite/Auth/OAuth2/Dailymotion.php"
        | "src/Appwrite/Auth/OAuth2/Disqus.php"
        | "src/Appwrite/Auth/OAuth2/Netlify.php"
        | "src/Appwrite/Auth/OAuth2/Podio.php"
        | "src/Appwrite/Auth/OAuth2/Webflow.php"
        | "src/Appwrite/Auth/OAuth2/Yahoo.php"
        | "src/Appwrite/Auth/OAuth2/Yandex.php"
        | "src/Appwrite/Auth/OAuth2/Instagram.php"
        | "src/Appwrite/Auth/OAuth2/Kakao.php"
        | "src/Appwrite/Auth/OAuth2/Paypal.php"
        | "src/Appwrite/Auth/OAuth2/PaypalSandbox.php"
        | "src/Appwrite/Auth/OAuth2/Salesforce.php"
        | "src/Appwrite/Auth/OAuth2/Stripe.php"
        | "src/Appwrite/Auth/OAuth2/TikTok.php"
        | "src/Appwrite/Auth/OAuth2/WorkOS.php"
        | "src/Appwrite/Auth/OAuth2/Yammer.php"
        | "src/Appwrite/Auth/OAuth2/Zoho.php"
        | "src/Appwrite/Auth/OAuth2/Tradeshift.php"
        | "src/Appwrite/Auth/OAuth2/TradeshiftBox.php"
        | "src/Appwrite/Auth/OAuth2/Vipps.php"
        | "src/Appwrite/Auth/OAuth2/VippsSandbox.php"
        | "src/Appwrite/Auth/OAuth2/Auth0.php"
        | "src/Appwrite/Auth/OAuth2/Authentik.php"
        | "src/Appwrite/Auth/OAuth2/FusionAuth.php"
        | "src/Appwrite/Auth/OAuth2/Keycloak.php"
        | "src/Appwrite/Auth/OAuth2/Oidc.php"
        | "src/Appwrite/Auth/OAuth2/Okta.php"
        | "src/Appwrite/Auth/OAuth2/Patreon.php"
        | "src/Appwrite/Auth/OAuth2/Bitbucket.php"
        | "src/Appwrite/Auth/OAuth2/Box.php"
        | "src/Appwrite/Auth/OAuth2/Discord.php"
        | "src/Appwrite/Auth/OAuth2/Github.php"
        | "src/Appwrite/Auth/OAuth2/Gitlab.php"
        | "src/Appwrite/Auth/OAuth2/Google.php"
        | "src/Appwrite/Auth/OAuth2/Linkedin.php"
        | "src/Appwrite/Auth/OAuth2/Microsoft.php"
        | "src/Appwrite/Auth/OAuth2/Reddit.php"
        | "src/Appwrite/Auth/OAuth2/Slack.php"
        | "src/Appwrite/Auth/OAuth2/Spotify.php"
        | "src/Appwrite/Auth/OAuth2/Twitch.php"
        | "src/Appwrite/Auth/OAuth2/Mock.php"
        | "src/Appwrite/Auth/OAuth2/MockLinkOnly.php"
        | "src/Appwrite/Auth/OAuth2/MockNoEmail.php"
        | "src/Appwrite/Auth/OAuth2/MockUnverified.php" => {
            Some("crates/fullboard/worker/src/account/oauth2/complete/provider.rs")
        }
        "src/Appwrite/Auth/OIDC/IdTokenVerifier.php"
        | "src/Appwrite/Auth/OIDC/Jwks.php"
        | "src/Appwrite/Auth/OIDC/JWT.php" => {
            Some("crates/fullboard/worker/src/account/authenticate/native_oidc/token.rs")
        }
        "src/Appwrite/Platform/Modules/Mock/Http/Mock/Tests/General/OAuth2/IdToken/Get.php"
        | "src/Appwrite/Platform/Modules/Mock/Http/Mock/Tests/General/OAuth2/JWKS/Get.php" => {
            Some("crates/fullboard/worker/src/oidc_mock.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Mock/Http/Mock/Tests/General/OAuth2/")
            && path.ends_with("/Get.php") =>
        {
            Some("crates/fullboard/worker/src/oauth2_mock.rs")
        }
        "src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/Base.php"
        | "src/Appwrite/Platform/Modules/Projects/Http/Projects/OAuth2/Update.php"
        | "src/Appwrite/Platform/Modules/Mock/Http/Mock/Tests/General/OAuth2/Native/Update.php" => {
            Some("crates/fullboard/worker/src/project/oauth2/update.rs")
        }
        path if oauth2_update_action(path) => Some("crates/fullboard/worker/src/project/oauth2/update.rs"),
        "src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/Get.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/XList.php" => {
            Some("crates/fullboard/worker/src/project/oauth2.rs")
        }
        "src/Appwrite/Platform/Modules/Console/Http/Scopes/Project/XList.php"
        | "src/Appwrite/Platform/Modules/Console/Http/Scopes/Organization/XList.php"
        | "src/Appwrite/Platform/Modules/Console/Http/OAuth2Providers/XList.php"
        | "src/Appwrite/Platform/Modules/Console/Http/Versions/Get.php"
        | "src/Appwrite/Platform/Modules/Console/Http/Variables/Get.php"
        | "src/Appwrite/Platform/Modules/Console/Http/Resources/Get.php" => {
            Some("crates/fullboard/worker/src/console.rs")
        }
        "app/config/scopes/project.php" | "app/config/scopes/organization.php" | "app/config/sdks.php" => {
            Some("crates/fullboard/worker/build/console.rs")
        }
        path if console_redirect(path).is_some()
            || path == "src/Appwrite/Platform/Modules/Console/Http/Redirects/Base.php" =>
        {
            Some("crates/fullboard/worker/src/console/redirects.rs")
        }
        "src/Appwrite/Platform/Modules/Projects/Http/Projects/XList.php"
        | "src/Appwrite/Platform/Modules/Organization/Http/Projects/XList.php"
        | "src/Appwrite/Platform/Modules/Organization/Http/Projects/Get.php" => {
            Some("crates/fullboard/worker/src/project/directory.rs")
        }
        "src/Appwrite/Platform/Modules/Projects/Http/Projects/Create.php"
        | "src/Appwrite/Platform/Modules/Projects/Http/Projects/Update.php"
        | "src/Appwrite/Platform/Modules/Organization/Http/Projects/Create.php"
        | "src/Appwrite/Platform/Modules/Organization/Http/Projects/Update.php"
        | "src/Appwrite/Platform/Modules/Organization/Http/Projects/Delete.php" => {
            Some("crates/fullboard/worker/src/project/directory/write.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Organization/Http/Projects/Keys/") => {
            Some("crates/fullboard/worker/src/project/directory/organization_keys.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Organization/Http/Transfers/") => {
            Some("crates/fullboard/worker/src/project/directory/transfers.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Projects/Http/Schedules/") => {
            Some("crates/fullboard/worker/src/project/directory/schedules.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Projects/Http/Stages/") => {
            Some("crates/fullboard/worker/src/project/directory/stages.rs")
        }
        "src/Appwrite/Platform/Modules/Projects/Http/Projects/Team/Update.php" => {
            Some("crates/fullboard/worker/src/project/directory/team.rs")
        }
        "src/Appwrite/Platform/Modules/Projects/Http/Projects/Auth/MockNumbers/Update.php" => {
            Some("crates/fullboard/worker/src/project/directory/mocks.rs")
        }
        "src/Appwrite/Platform/Modules/Projects/Http/Projects/Templates/Email/Delete.php" => {
            Some("crates/fullboard/worker/src/project/templates.rs")
        }
        "bin/schedule-functions"
        | "src/Appwrite/Platform/Tasks/ScheduleFunctions.php"
        | "src/Appwrite/Schedule/Source/Functions.php" => {
            Some("crates/fullboard/worker/src/project/function_executions/recurring.rs")
        }
        "bin/schedule-messages"
        | "src/Appwrite/Platform/Tasks/ScheduleMessages.php"
        | "src/Appwrite/Schedule/Source/Messages.php" => Some("crates/fullboard/worker/src/messaging/dispatch.rs"),
        "src/Appwrite/Platform/Workers/Messaging.php" => Some("crates/fullboard/worker/src/messaging/dispatch.rs"),
        "src/Appwrite/Platform/Workers/Functions.php" => {
            Some("crates/fullboard/worker/src/project/function_executions/event_dispatch.rs")
        }
        "src/Appwrite/Platform/Modules/Proxy/Http/Rules/API/Create.php"
        | "src/Appwrite/Platform/Modules/Proxy/Action.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Get.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/XList.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Delete.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Status/Update.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Redirect/Create.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Redirect/Update.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Function/Create.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Function/Update.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Site/Create.php"
        | "src/Appwrite/Platform/Modules/Proxy/Http/Rules/Site/Update.php"
        | "src/Appwrite/Utopia/Database/Validator/Queries/Rules.php"
        | "src/Appwrite/Utopia/Response/Model/Rule.php"
        | "src/Appwrite/Utopia/Response/Model/RuleRecord.php"
        | "src/Appwrite/Utopia/Response/Model/RuleList.php" => Some("crates/fullboard/worker/src/project/proxy.rs"),
        "src/Appwrite/Platform/Modules/Project/Http/Project/Get.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Delete.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Passwords/Delete.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Sessions/Delete.php" => {
            Some("crates/fullboard/worker/src/project.rs")
        }
        "src/Appwrite/Utopia/Response/Model/Project.php" => Some("crates/fullboard/worker/src/project/model.rs"),
        "src/Appwrite/Platform/Modules/Project/Http/Project/AuthMethods/Update.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Protocols/Update.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Services/Update.php" => {
            Some("crates/fullboard/worker/src/project/controls.rs")
        }
        "src/Appwrite/Platform/Modules/Project/Http/Project/Labels/Update.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Prefs/Get.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Prefs/Update.php" => {
            Some("crates/fullboard/worker/src/project/metadata.rs")
        }
        "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/Create.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/Delete.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/Get.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/Update.php"
        | "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/XList.php"
        | "src/Appwrite/Utopia/Database/Validator/Queries/Keys.php" => {
            Some("crates/fullboard/worker/src/project/keys.rs")
        }
        "src/Appwrite/Platform/Modules/Project/Http/Project/Keys/Ephemeral/Create.php"
        | "src/Appwrite/Auth/Key.php" => Some("crates/fullboard/worker/src/project/keys/ephemeral.rs"),
        "src/Appwrite/Network/Platform.php"
        | "src/Appwrite/Network/Validator/Fingerprint.php"
        | "src/Appwrite/Utopia/Database/Validator/Queries/Platforms.php" => {
            Some("crates/fullboard/worker/src/project/platforms.rs")
        }
        "src/Appwrite/Network/Validator/Origin.php" | "app/config/platform.php" => {
            Some("crates/fullboard/worker/src/origin.rs")
        }
        "src/Appwrite/Network/Cors.php" | "app/config/cors.php" | "app/controllers/general.php" => {
            Some("crates/fullboard/worker/src/cors.rs")
        }
        "src/Appwrite/Transformation/Adapter/Preview.php" => {
            Some("crates/fullboard/worker/src/static_sites/preview_banner.html")
        }
        "src/Appwrite/Utopia/Database/Validator/Queries/Logs.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Logs/Get.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Logs/XList.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Logs/Delete.php" => {
            Some("crates/fullboard/worker/src/project/site_logs.rs")
        }
        "app/config/runtimes.php"
        | "app/config/runtimes-v2.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Runtimes/XList.php"
        | "src/Appwrite/Utopia/Response/Model/Runtime.php" => Some("crates/fullboard/worker/src/runtimes.rs"),
        "src/Appwrite/Platform/Modules/Functions/Http/Executions/Get.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Executions/XList.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Executions/Delete.php" => {
            Some("crates/fullboard/worker/src/project/function_executions.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Executions/Create.php" => {
            Some("crates/fullboard/worker/src/project/function_executions/create.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Functions/Http/Variables/")
            || path.starts_with("src/Appwrite/Platform/Modules/Sites/Http/Variables/")
            || path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/Variables/") =>
        {
            Some("crates/fullboard/worker/src/project/compute/variables.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Specifications/XList.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Specifications/XList.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Frameworks/XList.php" => {
            Some("crates/fullboard/worker/src/project/compute/descriptors.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Functions/Get.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Functions/XList.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/Get.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/XList.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Get.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Deployments/XList.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Get.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/XList.php" => {
            Some("crates/fullboard/worker/src/project/compute.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Functions/Deployment/Update.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/Deployment/Update.php" => {
            Some("crates/fullboard/worker/src/project/compute/activation.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Functions/Create.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Functions/Update.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Functions/Delete.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/Create.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/Update.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Sites/Delete.php" => {
            Some("crates/fullboard/worker/src/project/compute/mutations.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Status/Update.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Delete.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Status/Update.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Delete.php" => {
            Some("crates/fullboard/worker/src/project/compute/deployment_mutation.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Create.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Create.php" => {
            Some("crates/fullboard/worker/src/project/compute/uploads.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Download/Get.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Download/Get.php" => {
            Some("crates/fullboard/worker/src/project/compute/downloads.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Duplicate/Create.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Duplicate/Create.php" => {
            Some("crates/fullboard/worker/src/project/compute/duplicates.rs")
        }
        "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Template/Create.php"
        | "src/Appwrite/Platform/Modules/Functions/Http/Deployments/Vcs/Create.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Template/Create.php"
        | "src/Appwrite/Platform/Modules/Sites/Http/Deployments/Vcs/Create.php" => {
            Some("crates/fullboard/worker/src/project/compute/remote.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/MockPhone/") => {
            Some("crates/fullboard/worker/src/project/mocks.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/Templates/Email/") => {
            Some("crates/fullboard/worker/src/project/templates.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/SMTP/") => {
            Some("crates/fullboard/worker/src/project/smtp.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/LDAP/") => {
            Some("crates/fullboard/worker/src/project/ldap.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/Videos/Profiles/") => {
            Some("crates/fullboard/worker/src/project/videos.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/Platforms/")
            || path.starts_with("src/Appwrite/Utopia/Response/Model/Platform") =>
        {
            Some("crates/fullboard/worker/src/project/platforms.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Project/Http/Project/Policies/")
            || path.starts_with("src/Appwrite/Utopia/Response/Model/Policy") =>
        {
            Some("crates/fullboard/worker/src/project/policies.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/GraphQL/Http/GraphQL/") => {
            Some("crates/fullboard/worker/src/graphql.rs")
        }
        "src/Appwrite/Platform/Modules/GraphQL/Base.php" => Some("crates/fullboard/worker/src/graphql/transport.rs"),
        "src/Appwrite/Platform/Modules/GraphQL/Http/Init.php"
        | "src/Appwrite/Platform/Modules/GraphQL/Http/Shutdown.php"
        | "src/Appwrite/GraphQL/Resolvers.php"
        | "src/Appwrite/GraphQL/ResolverLock.php" => Some("crates/fullboard/worker/src/graphql.rs"),
        "src/Appwrite/GraphQL/Schema.php" | "src/Appwrite/GraphQL/Types/Mapper.php" => {
            Some("crates/fullboard/worker/build/graphql.rs")
        }
        "src/Appwrite/GraphQL/Types.php"
        | "src/Appwrite/GraphQL/Types/Registry.php"
        | "src/Appwrite/GraphQL/Types/Json.php"
        | "src/Appwrite/GraphQL/Types/Assoc.php"
        | "src/Appwrite/GraphQL/Types/InputFile.php" => Some("crates/fullboard/worker/src/graphql/schema.rs"),
        "app/realtime.php"
        | "app/init/realtime/connection.php"
        | "src/Appwrite/Realtime/Message/Dispatcher.php"
        | "src/Appwrite/Realtime/Message/Handlers/Authentication.php"
        | "src/Appwrite/Realtime/Message/Handlers/Ping.php"
        | "src/Appwrite/Realtime/Message/Handlers/Subscribe.php"
        | "src/Appwrite/Realtime/Message/Handlers/Unsubscribe.php" => Some("crates/fullboard/worker/src/realtime.rs"),
        "src/Appwrite/Realtime/Message/Validators/SubscribePayload.php"
        | "src/Appwrite/Realtime/Message/Validators/UnsubscribePayload.php"
        | "src/Appwrite/Utopia/Database/RuntimeQuery.php" => Some("crates/fullboard/worker/src/realtime/protocol.rs"),
        "src/Appwrite/Realtime/Event/Handler.php" | "src/Appwrite/Messaging/Adapter/Realtime.php" => {
            Some("crates/fullboard/worker/src/realtime/delivery.rs")
        }
        "src/Appwrite/Realtime/EventTailRegistry.php" => Some("crates/fullboard/worker/src/realtime/tail.rs"),
        "src/Appwrite/Auth/Passkey/Ceremony.php"
        | "packages/auth/src/Passkeys/Ceremony.php"
        | "packages/auth/src/Passkeys/Counter.php" => Some("crates/fullboard/worker/src/account/passkeys/webauthn.rs"),
        "src/Appwrite/Auth/Passkey/Challenges.php" => {
            Some("crates/fullboard/worker/migrations/0032_passkey_ceremonies.sql")
        }
        "src/Appwrite/Auth/AuthDevice.php" | "src/Appwrite/Utopia/Response/Model/Device.php" => {
            Some("crates/fullboard/worker/src/account/devices.rs")
        }
        "src/Appwrite/Realtime/Message/Handlers/Presence.php"
        | "src/Appwrite/Presences/State.php"
        | "src/Appwrite/Utopia/Response/Model/Presence.php"
        | "src/Appwrite/Utopia/Response/Model/PresenceList.php" => Some("crates/fullboard/worker/src/presences.rs"),
        path if path.starts_with("src/Appwrite/Platform/Modules/Presences/HTTP/") => {
            Some("crates/fullboard/worker/src/presences.rs")
        }
        VERSION_ACTION
        | "src/Appwrite/Platform/Modules/Health/Http/Health/Get.php"
        | "src/Appwrite/Platform/Modules/Health/Http/Health/DB/Get.php"
        | "src/Appwrite/Platform/Modules/Health/Http/Health/Storage/Get.php" => {
            Some("crates/fullboard/worker/src/health.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Health/") => {
            Some("crates/fullboard/worker/src/health.rs")
        }
        "src/Appwrite/Platform/Modules/Account/Http/Account/Get.php"
        | "src/Appwrite/Platform/Modules/Account/Http/Account/Prefs/Get.php"
        | "src/Appwrite/Platform/Modules/Account/Http/Account/Prefs/Update.php" => {
            Some("crates/fullboard/worker/src/account.rs")
        }
        "src/Appwrite/Platform/Modules/Databases/Http/Databases/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/DocumentsDB/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/VectorsDB/Get.php"
        | DATABASE_LIST_ACTION
        | TABLES_LIST_ACTION
        | DOCUMENTS_LIST_ACTION
        | VECTORS_LIST_ACTION => Some("crates/fullboard/worker/src/databases.rs"),
        "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Attributes/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Indexes/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Columns/Get.php"
        | "src/Appwrite/Platform/Modules/Databases/Http/TablesDB/Tables/Indexes/Get.php" => {
            Some("crates/fullboard/worker/src/collections.rs")
        }
        path if SCHEMA_LIST_ACTIONS.contains(&path) || TYPED_COLLECTION_READ_ACTIONS.contains(&path) => {
            Some("crates/fullboard/worker/src/collections.rs")
        }
        path if RECORD_ACTIONS.contains(&path) => Some("crates/fullboard/worker/src/records.rs"),
        path if RECORD_WRITE_ACTIONS.contains(&path) => Some("crates/fullboard/worker/src/records/writes.rs"),
        path if RECORD_UPSERT_ACTIONS.contains(&path) => Some("crates/fullboard/worker/src/records/writes/upsert.rs"),
        path if RECORD_NUMERIC_ACTIONS.contains(&path) => Some("crates/fullboard/worker/src/records/writes/numeric.rs"),
        path if transaction_action(path) && path.ends_with("/Operations/Create.php") => {
            Some("crates/fullboard/worker/src/transactions/operations.rs")
        }
        path if transaction_action(path) => Some("crates/fullboard/worker/src/transactions.rs"),
        path if RECORD_BATCH_UPSERT_ACTIONS.contains(&path) => {
            Some("crates/fullboard/worker/src/records/writes/bulk.rs")
        }
        path if RECORD_QUERY_MUTATION_ACTIONS.contains(&path) => {
            Some("crates/fullboard/worker/src/records/writes/mutations.rs")
        }
        path if CATALOG_WRITE_ACTIONS.contains(&path) => Some("crates/fullboard/worker/src/catalog_writes.rs"),
        path if schema_write_action(path) => Some("crates/fullboard/worker/src/schema_writes.rs"),
        "src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Preview/Get.php" => {
            Some("crates/fullboard/worker/src/storage/files/preview.rs")
        }
        "src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php" => {
            Some("crates/fullboard/worker/src/storage/files/upload.rs")
        }
        path if storage_action(path) => Some("crates/fullboard/worker/src/storage.rs"),
        path if file_token_action(path) => Some("crates/fullboard/worker/src/storage/tokens.rs"),
        path if identity_target(path).is_some() => identity_target(path),
        path if path.starts_with("src/Appwrite/Platform/Modules/Locale/Http/Locale/") => {
            Some("crates/fullboard/worker/src/locale.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Avatars/") => {
            Some("crates/fullboard/worker/src/avatars.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Webhooks/") => {
            Some("crates/fullboard/worker/src/webhooks.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Videos/") => {
            Some("crates/fullboard/worker/src/videos.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Migrations/") => {
            Some("crates/fullboard/worker/src/migrations.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Reviews/")
            || path.starts_with("src/Appwrite/Platform/Modules/Advisor/") =>
        {
            Some("crates/fullboard/worker/src/reviews.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Notifications/") => {
            Some("crates/fullboard/worker/src/notifications.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Usage/") => {
            Some("crates/fullboard/worker/src/usage.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/VCS/") => Some("crates/fullboard/worker/src/vcs.rs"),
        path if path.starts_with("src/Appwrite/Platform/Modules/S3/") => Some("crates/fullboard/worker/src/s3.rs"),
        path if path.starts_with("src/Appwrite/Platform/Modules/Alerts/") => {
            Some("crates/fullboard/worker/src/alerts.rs")
        }
        path if path.starts_with("src/Appwrite/Platform/Modules/Mock/") => Some("crates/fullboard/worker/src/mock.rs"),
        _ => None,
    }
}

fn port_state(source: &str) -> &'static str {
    match source {
        DATABASE_LIST_ACTION | TABLES_LIST_ACTION | DOCUMENTS_LIST_ACTION | VECTORS_LIST_ACTION => {
            "partially_implemented"
        }
        "app/controllers/general.php" | "app/config/platform.php" | "src/Appwrite/Network/Validator/Origin.php" => {
            "partially_implemented"
        }
        "src/Appwrite/Transformation/Adapter/Preview.php" => "partially_implemented",
        "app/config/runtimes.php" | "app/config/runtimes-v2.php" => "partially_implemented",
        path if port_target(path).is_some_and(|target| target.contains("/graphql")) => "partially_implemented",
        path if port_target(path).is_some_and(|target| target.starts_with("crates/fullboard/worker/src/console")) => {
            "partially_implemented"
        }
        path if port_target(path).is_some_and(|target| {
            matches!(
                target,
                "crates/fullboard/worker/src/project/compute/duplicates.rs"
                    | "crates/fullboard/worker/src/project/compute/mutations/fields.rs"
                    | "crates/fullboard/worker/src/project/compute/remote.rs"
                    | "crates/fullboard/worker/src/project/directory.rs"
                    | "crates/fullboard/worker/src/project/directory/write.rs"
            )
        }) =>
        {
            "partially_implemented"
        }
        path if port_target(path)
            .is_some_and(|target| target.starts_with("crates/fullboard/worker/src/messaging/dispatch")) =>
        {
            "partially_implemented"
        }
        path if port_target(path).is_some_and(|target| target.starts_with("crates/fullboard/worker/src/mqtt")) => {
            "partially_implemented"
        }
        path if port_target(path) == Some("crates/fullboard/worker/src/presences.rs") => "partially_implemented",
        path if port_target(path).is_some_and(|target| {
            matches!(
                target,
                "crates/fullboard/worker/src/avatars.rs"
                    | "crates/fullboard/worker/src/videos.rs"
                    | "crates/fullboard/worker/src/migrations.rs"
                    | "crates/fullboard/worker/src/reviews.rs"
                    | "crates/fullboard/worker/src/s3.rs"
                    | "crates/fullboard/worker/src/project/smtp.rs"
                    | "crates/fullboard/worker/src/project/ldap.rs"
            )
        }) =>
        {
            "partially_implemented"
        }
        path if port_target(path)
            .is_some_and(|target| target.starts_with("crates/fullboard/worker/src/account/oauth2")) =>
        {
            "partially_implemented"
        }
        path if SCHEMA_LIST_ACTIONS.contains(&path)
            || TYPED_COLLECTION_READ_ACTIONS.contains(&path)
            || RECORD_ACTIONS.contains(&path)
            || RECORD_WRITE_ACTIONS.contains(&path)
            || RECORD_UPSERT_ACTIONS.contains(&path)
            || RECORD_BATCH_UPSERT_ACTIONS.contains(&path)
            || RECORD_NUMERIC_ACTIONS.contains(&path)
            || transaction_action(path)
            || RECORD_QUERY_MUTATION_ACTIONS.contains(&path)
            || CATALOG_WRITE_ACTIONS.contains(&path)
            || schema_write_action(path)
            || storage_action(path) =>
        {
            "partially_implemented"
        }
        _ if port_target(source).is_some() => "implemented_unverified",
        _ => "pending",
    }
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Serialize)]
struct Source<'a> {
    id: &'a str,
    mode: &'a str,
    kind: &'a str,
    path: &'a str,
}

#[derive(Serialize)]
struct FileRecord<'a> {
    reference: &'static str,
    source: &'a Source<'a>,
    component: &'a str,
    owner: Option<&'static str>,
    role: &'static str,
    decision: Option<&'static str>,
    target: Option<&'a str>,
    contract_ids: Vec<String>,
    test_ids: Vec<String>,
    evidence: Option<String>,
    state: &'static str,
}

#[derive(Serialize)]
struct Contract<'a> {
    id: String,
    source_path: &'a str,
    line: Option<usize>,
    kind: &'static str,
    method: Option<String>,
    path_or_name: Option<String>,
    source_expression: Option<String>,
    blocker: Option<&'static str>,
    state: &'static str,
}

fn git_tree(revision: &str) -> Result<String> {
    let result = Command::new("git").args(["ls-tree", "-rz", "--full-tree", revision]).output()?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).trim().to_owned().into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

struct GitBlobs {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl GitBlobs {
    fn start() -> Result<Self> {
        let mut child =
            Command::new("git").args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().ok_or("git stdin unavailable")?;
        let output = BufReader::new(child.stdout.take().ok_or("git stdout unavailable")?);
        Ok(Self { child, input, output })
    }

    fn read(&mut self, id: &str) -> Result<String> {
        writeln!(self.input, "{id}")?;
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        let mut fields = header.split_whitespace();
        if fields.next() != Some(id) || fields.next() != Some("blob") {
            return Err(format!("unexpected Git response for {id}: {header}").into());
        }
        let size = fields.next().ok_or("missing blob size")?.parse()?;
        let mut bytes = vec![0; size];
        self.output.read_exact(&mut bytes)?;
        let mut terminator = [0];
        self.output.read_exact(&mut terminator)?;
        if terminator != [b'\n'] {
            return Err(format!("invalid Git blob terminator for {id}").into());
        }
        Ok(String::from_utf8(bytes)?)
    }

    fn finish(self) -> Result<()> {
        let Self { mut child, input, output } = self;
        drop(input);
        drop(output);
        if !child.wait()?.success() {
            return Err("git cat-file failed".into());
        }
        Ok(())
    }
}

struct RoutePatterns {
    registration: Regex,
    method_setter: Regex,
    method: Regex,
    literal: Regex,
    oauth2_provider: Regex,
}

impl RoutePatterns {
    fn new() -> Result<Self> {
        Ok(Self {
            registration: Regex::new(
                r#"(?m)->(?P<setter>setHttpPath|httpAlias)\s*\((?P<path>[^\r\n]*?)\)[ \t]*(?:;|\r?$|->)|\bHttp::(?P<verb>get|post|put|patch|delete|options|head|any)\s*\((?P<static_path>[^\r\n]*?)\)"#,
            )?,
            method_setter: Regex::new(r"->setHttpMethods?\s*\(([^)]*)\)")?,
            method: Regex::new(r"HTTP_REQUEST_METHOD_([A-Z]+)")?,
            literal: Regex::new(r#"^(?:'(/[^']*)'|"(/[^"\$]*)")$"#)?,
            oauth2_provider: Regex::new(
                r"function\s+getProviderId\(\)\s*:\s*string\s*\{\s*return\s+'([a-zA-Z0-9-]+)'\s*;",
            )?,
        })
    }

    fn discover<'a>(&self, source: &'a Source<'a>, content: &str) -> Vec<Contract<'a>> {
        let mut previous = 0;
        let mut routes = Vec::new();
        let mut last_methods = Vec::new();

        for found in self.registration.captures_iter(content) {
            let full = found.get(0).expect("complete regex match");
            let line = content[..full.start()].bytes().filter(|byte| *byte == b'\n').count() + 1;
            let expression = found
                .name("path")
                .or_else(|| found.name("static_path"))
                .expect("path or static_path capture")
                .as_str()
                .trim();
            let path = self
                .literal
                .captures(expression)
                .and_then(|literal| literal.get(1).or_else(|| literal.get(2)).map(|m| m.as_str()));
            let setter = found.name("setter").map(|value| value.as_str());
            let kind = if setter == Some("httpAlias") { "http_alias" } else { "http" };
            let methods: Vec<_> = match (found.name("verb"), setter) {
                (Some(verb), _) => vec![Some(verb.as_str().to_ascii_uppercase())],
                (_, Some("httpAlias")) => last_methods.clone(),
                _ => self
                    .method_setter
                    .captures_iter(&content[previous..full.start()])
                    .last()
                    .map(|setter| {
                        self.method.captures_iter(&setter[1]).map(|method| Some(method[1].to_owned())).collect()
                    })
                    .unwrap_or_default(),
            };
            let methods = if methods.is_empty() { vec![None] } else { methods };
            last_methods.clone_from(&methods);
            previous = full.end();

            for method in methods {
                let verb = method.as_deref().unwrap_or("unresolved");
                let id = format!("{kind}:{}:{line}:{verb}", source.path);
                let blocker = (source.path == NTP_ACTION).then_some(
                    "The reference checks clock drift against an external UDP NTP server; the target requires Cloudflare-only networking.",
                );
                let state = match (path, method.as_deref()) {
                    _ if blocker.is_some() => "blocked",
                    (Some(_), Some(_)) if port_target(source.path).is_some() => port_state(source.path),
                    (Some(_), Some(_)) => "discovered",
                    _ => "requires_resolution",
                };
                routes.push(Contract {
                    id,
                    source_path: source.path,
                    line: Some(line),
                    kind,
                    method,
                    path_or_name: path.map(str::to_owned),
                    source_expression: path.is_none().then(|| expression.to_owned()),
                    blocker,
                    state,
                });
            }
        }
        if oauth2_update_action(source.path)
            && let Some(id) = self.oauth2_provider.captures(content).and_then(|found| found.get(1))
        {
            let path = format!("/v1/project/oauth2/{}", id.as_str());
            if let Some(route) = routes.iter_mut().find(|route| {
                route.method.as_deref() == Some("PATCH")
                    && route.source_expression.as_deref() == Some("'/v1/project/oauth2/' . $providerId")
            }) {
                route.path_or_name = Some(path);
                route.state = port_state(source.path);
            } else {
                let declaration = content[..id.start()].bytes().filter(|byte| *byte == b'\n').count() + 1;
                routes.push(Contract {
                    id: format!("http_oauth2_update:{}:PATCH", source.path),
                    source_path: source.path,
                    line: Some(declaration),
                    kind: "http_oauth2_update",
                    method: Some("PATCH".to_owned()),
                    path_or_name: Some(path),
                    source_expression: Some("Inherited OAuth2 Base route and getProviderId()".to_owned()),
                    blocker: None,
                    state: port_state(source.path),
                });
            }
        }
        routes
    }
}

fn oauth2_update_action(path: &str) -> bool {
    path.strip_prefix("src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/")
        .and_then(|path| path.strip_suffix("/Update.php"))
        .is_some_and(|provider| !provider.is_empty() && !provider.contains('/'))
}

fn parse_tree_entry(entry: &str) -> Result<Source<'_>> {
    let (header, path) = entry.split_once('\t').ok_or("invalid Git tree entry")?;
    let mut fields = header.split_whitespace();
    Ok(Source {
        mode: fields.next().ok_or("missing file mode")?,
        kind: fields.next().ok_or("missing entry kind")?,
        id: fields.next().ok_or("missing object id")?,
        path,
    })
}

fn role(source: &Source<'_>) -> &'static str {
    match source.path {
        path if path.starts_with("tests/") || path.contains("/tests/") => "test",
        path if reusable_media(path) => "asset",
        path if path.starts_with("app/config/") => "configuration",
        path if path.starts_with("bin/") || path.starts_with(".github/") => "operations",
        path if path.starts_with("public/sdk-") => "generated_sdk",
        path if path.starts_with("public/") || path.starts_with("app/assets/") => "asset",
        path if path.starts_with("docs/") || path.ends_with(".md") => "documentation",
        _ => "source_or_support",
    }
}

fn reusable_media(path: &str) -> bool {
    ["apps/console/public/", "public/images/", "app/config/avatars/"].into_iter().any(|prefix| path.starts_with(prefix))
        && path.rsplit_once('.').is_some_and(|(_, extension)| {
            matches!(
                extension,
                "avif"
                    | "gif"
                    | "ico"
                    | "jpeg"
                    | "jpg"
                    | "mov"
                    | "mp4"
                    | "png"
                    | "svg"
                    | "ttf"
                    | "webp"
                    | "woff"
                    | "woff2"
            )
        })
}

fn named_candidate(path: &str) -> Option<(&'static str, &str)> {
    if let Some(name) = path.strip_prefix("bin/") {
        return Some(("command", name));
    }

    if let Some(name) = path.strip_prefix("apps/console/src/routes/") {
        return Some(("console_route_source", name));
    }

    match path {
        "app/config/runtimes.php"
        | "app/config/runtimes-v2.php"
        | "app/config/frameworks.php"
        | "app/config/events.php"
        | "app/config/platform.php"
        | "app/config/oAuthProviders.php"
        | "app/config/workers.php"
        | "docker-compose.yml"
        | "docker-compose.separate.yml" => Some(("requires_expansion", path)),
        _ => None,
    }
}

fn console_redirect(path: &str) -> Option<&'static str> {
    match path.strip_prefix("src/Appwrite/Platform/Modules/Console/Http/Redirects/")? {
        "Root/Get.php" => Some("/"),
        "Login/Get.php" => Some("/login"),
        "Register/Get.php" => Some("/register/*"),
        "Auth/Get.php" => Some("/auth/*"),
        "Invite/Get.php" => Some("/invite"),
        "Recover/Get.php" => Some("/recover"),
        "MFA/Get.php" => Some("/mfa"),
        _ => None,
    }
}

fn realtime_contract(path: &str) -> Option<Contract<'_>> {
    let (kind, method, name) = match path {
        "app/realtime.php" => ("websocket", Some("GET".to_owned()), "/v1/realtime"),
        "src/Appwrite/Realtime/Event/Handler.php" => ("websocket_event", None, "event"),
        "src/Appwrite/Realtime/Message/Handlers/Authentication.php" => ("websocket_message", None, "authentication"),
        "src/Appwrite/Realtime/Message/Handlers/Ping.php" => ("websocket_message", None, "ping"),
        "src/Appwrite/Realtime/Message/Handlers/Presence.php" => ("websocket_message", None, "presence"),
        "src/Appwrite/Realtime/Message/Handlers/Subscribe.php" => ("websocket_message", None, "subscribe"),
        "src/Appwrite/Realtime/Message/Handlers/Unsubscribe.php" => ("websocket_message", None, "unsubscribe"),
        "src/Appwrite/Realtime/EventTailRegistry.php" => ("websocket_channel", None, "console.tail.<projectId>"),
        _ => return None,
    };
    Some(Contract {
        id: format!("{kind}:{path}"),
        source_path: path,
        line: None,
        kind,
        method,
        path_or_name: Some(name.to_owned()),
        source_expression: None,
        blocker: None,
        state: if port_target(path).is_some() { port_state(path) } else { "discovered" },
    })
}

fn mqtt_contracts(path: &str) -> impl Iterator<Item = Contract<'_>> {
    let entries: &[(&str, &str, Option<&str>)] = match path {
        "app/mqtt.php" => &[
            ("tcp", "mqtts://<host>:8883", Some("spectrum_tls_edge_unverified")),
            ("websocket", "wss://<host>:8084", Some("spectrum_tls_edge_unverified")),
        ],
        "src/Appwrite/Mqtt/Handler.php" => &[
            ("session", "MQTT session authentication and authorizations", None),
            ("controls", "MQTT connection properties, quotas and control responses", None),
        ],
        "src/Appwrite/Mqtt/Event/Handler.php" => &[("replay", "MQTT delivery and QoS 1 replay", None)],
        "src/Appwrite/Platform/Workers/Messaging.php" => &[("result", "Native push delivery result", None)],
        _ => &[],
    };
    entries.iter().map(move |&(operation, name, blocker)| Contract {
        id: format!("mqtt:{path}:{operation}"),
        source_path: path,
        line: None,
        kind: "mqtt",
        method: None,
        path_or_name: Some(name.to_owned()),
        source_expression: None,
        blocker,
        state: "partially_implemented",
    })
}

fn write_record(output: &mut impl Write, record: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *output, record)?;
    writeln!(output)?;
    Ok(())
}

/// Runs a media object command and maps its typed failure to the CLI contract:
/// `2` for malformed input, `1` for a rejected object whose bundle was written.
fn media(result: Result<()>) -> Result<()> {
    if let Err(error) = result {
        if let Some(failure) = error.downcast_ref::<storage::MediaFailure>() {
            eprintln!("fullboard-migration: {}", failure.message());
            std::process::exit(failure.code());
        }
        return Err(error);
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|mode| ops::handles(mode)) {
        return ops::run(&args);
    }
    if args.first().is_some_and(|mode| mode == "parity-http") {
        return parity_http::run(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "parity-realtime") {
        return parity_realtime::run(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "realtime-proof") {
        return parity_realtime::run_proof(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "proxy-edge-proof") {
        return proxy_edge_proof::run(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "oauth2-provider-proof") {
        return oauth2_provider_proof::run(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "site-assets") {
        return site_assets::prepare(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "site-assets-local") {
        return site_assets::load_local(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "graphql-contracts") {
        return graphql_registry::run(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "runtime-contracts") {
        return runtime_contracts::run(
            &args[1..],
            BufWriter::new(io::stdout().lock()),
            runtime_contracts::Export::Contracts,
        );
    }
    if args.first().is_some_and(|mode| mode == "runtime-catalog") {
        return runtime_contracts::run(
            &args[1..],
            BufWriter::new(io::stdout().lock()),
            runtime_contracts::Export::Catalog,
        );
    }
    if args.first().is_some_and(|mode| mode == "worker-bundle") {
        return compute_bundles::prepare(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "worker-bundle-local") {
        return compute_bundles::load_local(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "compute-archive") {
        return compute_archives::prepare(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "compute-archive-local") {
        return compute_archives::load_local(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "avatars-objects") {
        return media(storage::avatars_objects(&args[1..]));
    }
    if args.first().is_some_and(|mode| mode == "videos-objects") {
        return media(storage::videos_objects(&args[1..]));
    }
    if args.first().is_some_and(|mode| mode == "freeze-candidate") {
        return candidate::freeze(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "verify-candidate") {
        return candidate::verify(&args[1..]);
    }
    if args.first().is_some_and(|mode| mode == "check-candidate") {
        return candidate::check(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "lint") {
        return rules::lint(&args[1..], BufWriter::new(io::stdout().lock()));
    }
    if args.first().is_some_and(|mode| mode == "import-manifest" || mode == "verify-import") {
        return services::run_manifest(&args[0], &args[1..], BufWriter::new(io::stdout().lock()));
    }
    const USAGE: &str = "usage: fullboard-migration <files|contracts|graphql-contracts|runtime-contracts|runtime-catalog|projects-sql|compute-sql|rules-sql|teams-sql|users-sql|memberships-sql|sessions-sql|targets-sql|identities-sql|passkeys-sql|devices-sql|passkey-challenges-sql|presences-sql|messaging-sql|databases-sql|collections-sql|records-sql|record-relations-sql|transactions-sql|storage-sql|storage-objects|webhooks-sql|videos-sql|migrations-sql|migration-jobs-sql|reviews-sql|reports-sql|notifications-sql|usage-sql|alerts-sql|monitors-sql|schedules-sql|project-secrets-sql|project-transfers-sql|avatars-sql|avatars-objects|videos-objects|vcs-sql|import-manifest|verify-import|parity-http|parity-realtime|realtime-proof|proxy-edge-proof|oauth2-provider-proof|site-assets|site-assets-local|site-logs-sql|function-executions-sql|worker-bundle|worker-bundle-local|compute-archive|compute-archive-local|oidc-mock-jwk|freeze-candidate|verify-candidate|check-candidate|lint|queue-count-failed|queue-count-processing|queue-count-success|queue-retry|maintenance|retention|stats-resources|usage-setup|usage-verify|r2-orphans|vars|doctor>";
    let [mode] = args.as_slice() else {
        return Err(USAGE.into());
    };
    if mode == "oidc-mock-jwk" {
        return oidc_mock::write_key(BufWriter::new(io::stdout().lock()));
    }
    let importer = match mode.as_str() {
        "projects-sql" => Some(projects::write_sql as fn(_, _) -> _),
        "compute-sql" => Some(compute::write_sql as fn(_, _) -> _),
        "site-logs-sql" => Some(site_logs::write_sql as fn(_, _) -> _),
        "function-executions-sql" => Some(site_logs::write_functions_sql as fn(_, _) -> _),
        "rules-sql" => Some(rules::write_sql as fn(_, _) -> _),
        "teams-sql" => Some(teams::write_sql as fn(_, _) -> _),
        // Memberships, sessions, targets, identities and passkeys travel inside the
        // user document, so the identity child surfaces share the users importer.
        "users-sql" | "memberships-sql" | "sessions-sql" | "targets-sql" | "identities-sql" | "passkeys-sql" => {
            Some(users::write_sql as fn(_, _) -> _)
        }
        "devices-sql" => Some(devices::write_sql as fn(_, _) -> _),
        "passkey-challenges-sql" => Some(passkey_challenges::write_sql as fn(_, _) -> _),
        "presences-sql" => Some(presences::write_sql as fn(_, _) -> _),
        "messaging-sql" => Some(messaging::write_sql as fn(_, _) -> _),
        "databases-sql" => Some(databases::write_sql as fn(_, _) -> _),
        "collections-sql" => Some(collections::write_sql as fn(_, _) -> _),
        "records-sql" => Some(records::write_sql as fn(_, _) -> _),
        "record-relations-sql" => Some(records::write_relations_sql as fn(_, _) -> _),
        "transactions-sql" => Some(transactions::write_sql as fn(_, _) -> _),
        "storage-sql" => Some(storage::write_sql as fn(_, _) -> _),
        "storage-objects" => Some(storage::write_objects as fn(_, _) -> _),
        "webhooks-sql" => Some(services::write_webhooks_sql as fn(_, _) -> _),
        "videos-sql" => Some(services::write_videos_sql as fn(_, _) -> _),
        "migrations-sql" | "migration-jobs-sql" => Some(services::write_migrations_sql as fn(_, _) -> _),
        "reviews-sql" => Some(services::write_reviews_sql as fn(_, _) -> _),
        "reports-sql" => Some(services::write_reports_sql as fn(_, _) -> _),
        "notifications-sql" => Some(services::write_notifications_sql as fn(_, _) -> _),
        "usage-sql" => Some(services::write_usage_sql as fn(_, _) -> _),
        "alerts-sql" | "monitors-sql" => Some(services::write_alerts_sql as fn(_, _) -> _),
        "schedules-sql" => Some(services::write_schedules_sql as fn(_, _) -> _),
        "project-secrets-sql" => Some(project_secrets::write_sql as fn(_, _) -> _),
        "project-transfers-sql" => Some(services::write_transfers_sql as fn(_, _) -> _),
        "avatars-sql" => Some(services::write_avatars_sql as fn(_, _) -> _),
        "vcs-sql" => Some(services::write_vcs_sql as fn(_, _) -> _),
        "files" | "contracts" => None,
        _ => return Err(USAGE.into()),
    };
    if let Some(importer) = importer {
        return importer(io::stdin().lock(), BufWriter::new(io::stdout().lock()));
    }

    let tree = git_tree(REFERENCE)?;
    let candidate_tree = if mode == "files" { git_tree("HEAD")? } else { String::new() };
    let candidate = candidate_tree
        .split_terminator('\0')
        .map(|entry| parse_tree_entry(entry).map(|source| (source.path, source)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let mut git = GitBlobs::start()?;
    let patterns = RoutePatterns::new()?;
    let mut prepared_tests = parity_realtime::scenario_ids()?;
    parity_http::append_scenario_ids(&mut prepared_tests)?;
    oauth2_provider_proof::append_test_ids(&mut prepared_tests);
    for (contract, scenario) in [
        ("mqtt:app/mqtt.php:tcp", "tcp_stream"),
        ("mqtt:app/mqtt.php:websocket", "websocket_subprotocol"),
        ("mqtt:app/mqtt.php:websocket", "legacy_websocket_port"),
        ("mqtt:src/Appwrite/Mqtt/Handler.php:session", "session_isolation_and_revocation"),
        ("mqtt:src/Appwrite/Mqtt/Handler.php:controls", "wire_responses_and_quotas"),
        ("mqtt:src/Appwrite/Mqtt/Event/Handler.php:replay", "qos1_cross_transport_replay"),
        ("mqtt:src/Appwrite/Platform/Workers/Messaging.php:result", "native_delivery_result_and_recovery"),
    ] {
        prepared_tests.entry(contract.to_owned()).or_default().push(format!("messaging-dispatch-proof:{scenario}"));
    }
    let mut output = BufWriter::new(io::stdout().lock());
    for entry in tree.split_terminator('\0') {
        let source = parse_tree_entry(entry)?;
        let path = source.path;
        let mut contracts = Vec::new();
        if source.kind == "blob"
            && path.ends_with(".php")
            && (path.starts_with("src/Appwrite/Platform/Modules/") || path.starts_with("app/controllers/"))
        {
            contracts = patterns.discover(&source, &git.read(source.id)?);
        }
        if let Some((kind, name)) = named_candidate(path) {
            contracts.push(Contract {
                id: format!("{kind}:{path}"),
                source_path: path,
                line: None,
                kind,
                method: None,
                path_or_name: Some(name.to_owned()),
                source_expression: None,
                blocker: None,
                state: "requires_review",
            });
        }
        contracts.extend(realtime_contract(path));
        contracts.extend(mqtt_contracts(path));
        if let Some(redirect) = console_redirect(path) {
            contracts.push(Contract {
                id: format!("http_transport:{path}:GET"),
                source_path: path,
                line: None,
                kind: "http_transport",
                method: Some("GET".to_owned()),
                path_or_name: Some(redirect.to_owned()),
                source_expression: None,
                blocker: None,
                state: "partially_implemented",
            });
        }
        if path == "app/controllers/general.php" {
            for (line, operation, method) in [
                (1197, "origin", None),
                (1346, "preflight", Some("OPTIONS")),
                (920, "proxy-redirect", None),
                (263, "proxy-site-preview", None),
                (380, "proxy-site-static", None),
                (419, "proxy-function-worker", None),
                (596, "proxy-site-ssr-worker", None),
            ] {
                contracts.push(Contract {
                    id: format!("http_transport:{path}:{operation}"),
                    source_path: path,
                    line: Some(line),
                    kind: "http_transport",
                    method: method.map(str::to_owned),
                    path_or_name: Some(operation.to_owned()),
                    source_expression: None,
                    blocker: None,
                    state: "partially_implemented",
                });
            }
        }

        if mode == "contracts" {
            for contract in &contracts {
                write_record(&mut output, contract)?;
            }
        } else {
            let port = port_target(path);
            let reused = port.is_none()
                && source.kind == "blob"
                && source.mode == "100644"
                && reusable_media(path)
                && candidate.get(path).is_some_and(|target| {
                    target.kind == source.kind && target.mode == source.mode && target.id == source.id
                });
            let target = port.or(reused.then_some(path));
            write_record(
                &mut output,
                &FileRecord {
                    reference: REFERENCE,
                    source: &source,
                    component: path.split_once('/').map_or("root", |(component, _)| component),
                    owner: None,
                    role: role(&source),
                    decision: if reused { Some("reuse") } else { port.map(|_| "port") },
                    target,
                    test_ids: contracts
                        .iter()
                        .filter_map(|contract| prepared_tests.get(&contract.id))
                        .flatten()
                        .cloned()
                        .collect(),
                    contract_ids: contracts.into_iter().map(|contract| contract.id).collect(),
                    evidence: None,
                    state: if reused { "retained_unverified" } else { port_state(path) },
                },
            )?;
        }
    }
    output.flush()?;
    git.finish()
}
