// The D1 migrations, in order, as text modules: a project store applies the same
// files to its own SQLite (project_store.mjs). Wrangler's `Text` rule for
// `migrations/*.sql` (wrangler.toml) bundles them. Keep in step with
// `migrations/`: migrations-replay-proof.mjs fails when a file is missing here.

import m0 from "./migrations/0001_platform.sql";
import m1 from "./migrations/0002_sessions.sql";
import m2 from "./migrations/0003_account_profile.sql";
import m3 from "./migrations/0004_account_preferences.sql";
import m4 from "./migrations/0005_event_delivery.sql";
import m5 from "./migrations/0006_database_catalog.sql";
import m6 from "./migrations/0007_catalog_order.sql";
import m7 from "./migrations/0008_collection_catalog.sql";
import m8 from "./migrations/0009_data_records.sql";
import m9 from "./migrations/0010_record_writes.sql";
import m10 from "./migrations/0011_catalog_writes.sql";
import m11 from "./migrations/0012_schema_jobs.sql";
import m12 from "./migrations/0013_storage.sql";
import m13 from "./migrations/0014_storage_multipart.sql";
import m14 from "./migrations/0015_file_tokens.sql";
import m15 from "./migrations/0016_storage_previews.sql";
import m16 from "./migrations/0017_identity.sql";
import m17 from "./migrations/0018_mfa.sql";
import m18 from "./migrations/0019_session_jwt_ownership.sql";
import m19 from "./migrations/0020_users_catalog.sql";
import m20 from "./migrations/0021_teams.sql";
import m21 from "./migrations/0022_realtime.sql";
import m22 from "./migrations/0023_presences.sql";
import m23 from "./migrations/0024_graphql.sql";
import m24 from "./migrations/0025_email_tokens.sql";
import m25 from "./migrations/0026_email_login_tokens.sql";
import m26 from "./migrations/0027_account_tokens.sql";
import m27 from "./migrations/0028_blocked_account_tokens.sql";
import m28 from "./migrations/0029_external_identities.sql";
import m29 from "./migrations/0030_auth_devices.sql";
import m30 from "./migrations/0031_project_settings.sql";
import m31 from "./migrations/0032_passkey_ceremonies.sql";
import m32 from "./migrations/0033_project_keys.sql";
import m33 from "./migrations/0034_project_platforms.sql";
import m34 from "./migrations/0035_proxy_rules.sql";
import m35 from "./migrations/0036_proxy_hostnames.sql";
import m36 from "./migrations/0037_proxy_hostname_ownership.sql";
import m37 from "./migrations/0038_compute_deployment_catalog.sql";
import m38 from "./migrations/0039_static_site_assets.sql";
import m39 from "./migrations/0040_site_request_logs.sql";
import m40 from "./migrations/0041_compute_worker_bundles.sql";
import m41 from "./migrations/0042_function_executions.sql";
import m42 from "./migrations/0043_function_jobs.sql";
import m43 from "./migrations/0044_compute_catalog_models.sql";
import m44 from "./migrations/0045_compute_resource_mutations.sql";
import m45 from "./migrations/0046_recurring_function_schedules.sql";
import m46 from "./migrations/0047_deployment_mutations.sql";
import m47 from "./migrations/0048_compute_variables.sql";
import m48 from "./migrations/0049_project_variables.sql";
import m49 from "./migrations/0050_compute_runtime_metadata.sql";
import m50 from "./migrations/0051_function_event_dispatch.sql";
import m51 from "./migrations/0052_compute_source_uploads.sql";
import m52 from "./migrations/0053_compute_native_builds.sql";
import m53 from "./migrations/0054_compute_build_objects.sql";
import m54 from "./migrations/0055_compute_archive_import.sql";
import m55 from "./migrations/0056_compute_deployment_sequences.sql";
import m56 from "./migrations/0057_console_project_catalog.sql";
import m57 from "./migrations/0058_project_oauth2.sql";
import m58 from "./migrations/0059_session_provider_credentials.sql";
import m59 from "./migrations/0060_oidc_native.sql";
import m60 from "./migrations/0061_oauth2_session_refresh.sql";
import m61 from "./migrations/0062_oauth2_browser_flows.sql";
import m62 from "./migrations/0063_oauth2_login_proofs.sql";
import m63 from "./migrations/0064_oauth2_pkce.sql";
import m64 from "./migrations/0065_oauth2_oidc_endpoints.sql";
import m65 from "./migrations/0066_messaging_topics.sql";
import m66 from "./migrations/0067_messaging_target_sessions.sql";
import m67 from "./migrations/0068_messaging_providers.sql";
import m68 from "./migrations/0069_messaging_messages.sql";
import m69 from "./migrations/0070_messaging_message_dispatch.sql";
import m70 from "./migrations/0071_messaging_delivery_plans.sql";
import m71 from "./migrations/0072_messaging_push_ledger.sql";
import m72 from "./migrations/0073_mqtt_sessions.sql";
import m73 from "./migrations/0074_typed_record_realtime.sql";
import m74 from "./migrations/0075_record_create_batches.sql";
import m75 from "./migrations/0076_realtime_upserts.sql";
import m76 from "./migrations/0077_record_mutation_batches.sql";
import m77 from "./migrations/0078_record_batch_snapshots.sql";
import m78 from "./migrations/0079_transactions.sql";
import m79 from "./migrations/0080_transaction_validation.sql";
import m80 from "./migrations/0081_transaction_mutations.sql";
import m81 from "./migrations/0082_transaction_numeric_changes.sql";
import m82 from "./migrations/0083_transaction_upserts.sql";
import m83 from "./migrations/0084_transaction_bulk_creates.sql";
import m84 from "./migrations/0085_transaction_query_mutations.sql";
import m85 from "./migrations/0086_transaction_bulk_upserts.sql";
import m86 from "./migrations/0087_transaction_operation_batches.sql";
import m87 from "./migrations/0088_transaction_unit_upserts.sql";
import m88 from "./migrations/0089_transaction_numeric_specs.sql";
import m89 from "./migrations/0090_filtered_record_operators.sql";
import m90 from "./migrations/0091_transaction_operator_patches.sql";
import m91 from "./migrations/0092_transaction_operator_upserts.sql";
import m92 from "./migrations/0093_record_relations.sql";
import m93 from "./migrations/0094_transaction_relations.sql";
import m94 from "./migrations/0095_transaction_nested_documents.sql";
import m95 from "./migrations/0096_transaction_nested_updates.sql";
import m96 from "./migrations/0097_realtime_peer_updates.sql";
import m97 from "./migrations/0098_record_delete_plan.sql";
import m98 from "./migrations/0099_list_cache.sql";
import m99 from "./migrations/0100_messaging_delivery_metrics.sql";
import m100 from "./migrations/0101_target_sequences.sql";
import m101 from "./migrations/0103_record_query_operators.sql";
import m102 from "./migrations/0104_identity_email_ownership.sql";
import m103 from "./migrations/0105_avatar_photos.sql";
import m104 from "./migrations/0106_webhooks.sql";
import m105 from "./migrations/0107_videos.sql";
import m106 from "./migrations/0108_migrations.sql";
import m107 from "./migrations/0109_reviews.sql";
import m108 from "./migrations/0110_notifications_usage.sql";
import m109 from "./migrations/0111_project_platform.sql";
import m110 from "./migrations/0112_vcs.sql";
import m111 from "./migrations/0113_s3.sql";
import m112 from "./migrations/0114_console_admin.sql";
import m113 from "./migrations/0118_alerts.sql";
import m114 from "./migrations/0119_worker_jobs.sql";
import m115 from "./migrations/0130_outbox_autoincrement.sql";
import m116 from "./migrations/0131_relation_integrity.sql";
import m117 from "./migrations/0132_record_search_index.sql";
import m118 from "./migrations/0133_record_batch_previous.sql";
import m119 from "./migrations/0134_relation_validation.sql";
import m120 from "./migrations/0135_cleanup_indexes.sql";
import m121 from "./migrations/0136_storage_upload_envelope.sql";
import m122 from "./migrations/0137_worker_cron.sql";
import m123 from "./migrations/0138_worker_schedules.sql";
import m124 from "./migrations/0139_project_scoped_ids.sql";
import m125 from "./migrations/0140_compute_deployment_lookup.sql";
import m126 from "./migrations/0142_sql_hot_path_indexes.sql";
import m127 from "./migrations/0143_account_keys.sql";
import m128 from "./migrations/0144_project_metadata_secrets.sql";
import m129 from "./migrations/0145_retention.sql";
import m130 from "./migrations/0200_jobs_events.sql";
import m131 from "./migrations/0201_variable_secret_value_default.sql";
import m132 from "./migrations/0202_outbox_publish_claim.sql";
import m133 from "./migrations/0203_project_storage.sql";
import m134 from "./migrations/0204_store_migrations.sql";
import m135 from "./migrations/0205_record_sequence_backfill.sql";

export default [
  { name: "0001_platform.sql", sql: m0 },
  { name: "0002_sessions.sql", sql: m1 },
  { name: "0003_account_profile.sql", sql: m2 },
  { name: "0004_account_preferences.sql", sql: m3 },
  { name: "0005_event_delivery.sql", sql: m4 },
  { name: "0006_database_catalog.sql", sql: m5 },
  { name: "0007_catalog_order.sql", sql: m6 },
  { name: "0008_collection_catalog.sql", sql: m7 },
  { name: "0009_data_records.sql", sql: m8 },
  { name: "0010_record_writes.sql", sql: m9 },
  { name: "0011_catalog_writes.sql", sql: m10 },
  { name: "0012_schema_jobs.sql", sql: m11 },
  { name: "0013_storage.sql", sql: m12 },
  { name: "0014_storage_multipart.sql", sql: m13 },
  { name: "0015_file_tokens.sql", sql: m14 },
  { name: "0016_storage_previews.sql", sql: m15 },
  { name: "0017_identity.sql", sql: m16 },
  { name: "0018_mfa.sql", sql: m17 },
  { name: "0019_session_jwt_ownership.sql", sql: m18 },
  { name: "0020_users_catalog.sql", sql: m19 },
  { name: "0021_teams.sql", sql: m20 },
  { name: "0022_realtime.sql", sql: m21 },
  { name: "0023_presences.sql", sql: m22 },
  { name: "0024_graphql.sql", sql: m23 },
  { name: "0025_email_tokens.sql", sql: m24 },
  { name: "0026_email_login_tokens.sql", sql: m25 },
  { name: "0027_account_tokens.sql", sql: m26 },
  { name: "0028_blocked_account_tokens.sql", sql: m27 },
  { name: "0029_external_identities.sql", sql: m28 },
  { name: "0030_auth_devices.sql", sql: m29 },
  { name: "0031_project_settings.sql", sql: m30 },
  { name: "0032_passkey_ceremonies.sql", sql: m31 },
  { name: "0033_project_keys.sql", sql: m32 },
  { name: "0034_project_platforms.sql", sql: m33 },
  { name: "0035_proxy_rules.sql", sql: m34 },
  { name: "0036_proxy_hostnames.sql", sql: m35 },
  { name: "0037_proxy_hostname_ownership.sql", sql: m36 },
  { name: "0038_compute_deployment_catalog.sql", sql: m37 },
  { name: "0039_static_site_assets.sql", sql: m38 },
  { name: "0040_site_request_logs.sql", sql: m39 },
  { name: "0041_compute_worker_bundles.sql", sql: m40 },
  { name: "0042_function_executions.sql", sql: m41 },
  { name: "0043_function_jobs.sql", sql: m42 },
  { name: "0044_compute_catalog_models.sql", sql: m43 },
  { name: "0045_compute_resource_mutations.sql", sql: m44 },
  { name: "0046_recurring_function_schedules.sql", sql: m45 },
  { name: "0047_deployment_mutations.sql", sql: m46 },
  { name: "0048_compute_variables.sql", sql: m47 },
  { name: "0049_project_variables.sql", sql: m48 },
  { name: "0050_compute_runtime_metadata.sql", sql: m49 },
  { name: "0051_function_event_dispatch.sql", sql: m50 },
  { name: "0052_compute_source_uploads.sql", sql: m51 },
  { name: "0053_compute_native_builds.sql", sql: m52 },
  { name: "0054_compute_build_objects.sql", sql: m53 },
  { name: "0055_compute_archive_import.sql", sql: m54 },
  { name: "0056_compute_deployment_sequences.sql", sql: m55 },
  { name: "0057_console_project_catalog.sql", sql: m56 },
  { name: "0058_project_oauth2.sql", sql: m57 },
  { name: "0059_session_provider_credentials.sql", sql: m58 },
  { name: "0060_oidc_native.sql", sql: m59 },
  { name: "0061_oauth2_session_refresh.sql", sql: m60 },
  { name: "0062_oauth2_browser_flows.sql", sql: m61 },
  { name: "0063_oauth2_login_proofs.sql", sql: m62 },
  { name: "0064_oauth2_pkce.sql", sql: m63 },
  { name: "0065_oauth2_oidc_endpoints.sql", sql: m64 },
  { name: "0066_messaging_topics.sql", sql: m65 },
  { name: "0067_messaging_target_sessions.sql", sql: m66 },
  { name: "0068_messaging_providers.sql", sql: m67 },
  { name: "0069_messaging_messages.sql", sql: m68 },
  { name: "0070_messaging_message_dispatch.sql", sql: m69 },
  { name: "0071_messaging_delivery_plans.sql", sql: m70 },
  { name: "0072_messaging_push_ledger.sql", sql: m71 },
  { name: "0073_mqtt_sessions.sql", sql: m72 },
  { name: "0074_typed_record_realtime.sql", sql: m73 },
  { name: "0075_record_create_batches.sql", sql: m74 },
  { name: "0076_realtime_upserts.sql", sql: m75 },
  { name: "0077_record_mutation_batches.sql", sql: m76 },
  { name: "0078_record_batch_snapshots.sql", sql: m77 },
  { name: "0079_transactions.sql", sql: m78 },
  { name: "0080_transaction_validation.sql", sql: m79 },
  { name: "0081_transaction_mutations.sql", sql: m80 },
  { name: "0082_transaction_numeric_changes.sql", sql: m81 },
  { name: "0083_transaction_upserts.sql", sql: m82 },
  { name: "0084_transaction_bulk_creates.sql", sql: m83 },
  { name: "0085_transaction_query_mutations.sql", sql: m84 },
  { name: "0086_transaction_bulk_upserts.sql", sql: m85 },
  { name: "0087_transaction_operation_batches.sql", sql: m86 },
  { name: "0088_transaction_unit_upserts.sql", sql: m87 },
  { name: "0089_transaction_numeric_specs.sql", sql: m88 },
  { name: "0090_filtered_record_operators.sql", sql: m89 },
  { name: "0091_transaction_operator_patches.sql", sql: m90 },
  { name: "0092_transaction_operator_upserts.sql", sql: m91 },
  { name: "0093_record_relations.sql", sql: m92 },
  { name: "0094_transaction_relations.sql", sql: m93 },
  { name: "0095_transaction_nested_documents.sql", sql: m94 },
  { name: "0096_transaction_nested_updates.sql", sql: m95 },
  { name: "0097_realtime_peer_updates.sql", sql: m96 },
  { name: "0098_record_delete_plan.sql", sql: m97 },
  { name: "0099_list_cache.sql", sql: m98 },
  { name: "0100_messaging_delivery_metrics.sql", sql: m99 },
  { name: "0101_target_sequences.sql", sql: m100 },
  { name: "0103_record_query_operators.sql", sql: m101 },
  { name: "0104_identity_email_ownership.sql", sql: m102 },
  { name: "0105_avatar_photos.sql", sql: m103 },
  { name: "0106_webhooks.sql", sql: m104 },
  { name: "0107_videos.sql", sql: m105 },
  { name: "0108_migrations.sql", sql: m106 },
  { name: "0109_reviews.sql", sql: m107 },
  { name: "0110_notifications_usage.sql", sql: m108 },
  { name: "0111_project_platform.sql", sql: m109 },
  { name: "0112_vcs.sql", sql: m110 },
  { name: "0113_s3.sql", sql: m111 },
  { name: "0114_console_admin.sql", sql: m112 },
  { name: "0118_alerts.sql", sql: m113 },
  { name: "0119_worker_jobs.sql", sql: m114 },
  { name: "0130_outbox_autoincrement.sql", sql: m115 },
  { name: "0131_relation_integrity.sql", sql: m116 },
  { name: "0132_record_search_index.sql", sql: m117 },
  { name: "0133_record_batch_previous.sql", sql: m118 },
  { name: "0134_relation_validation.sql", sql: m119 },
  { name: "0135_cleanup_indexes.sql", sql: m120 },
  { name: "0136_storage_upload_envelope.sql", sql: m121 },
  { name: "0137_worker_cron.sql", sql: m122 },
  { name: "0138_worker_schedules.sql", sql: m123 },
  { name: "0139_project_scoped_ids.sql", sql: m124 },
  { name: "0140_compute_deployment_lookup.sql", sql: m125 },
  { name: "0142_sql_hot_path_indexes.sql", sql: m126 },
  { name: "0143_account_keys.sql", sql: m127 },
  { name: "0144_project_metadata_secrets.sql", sql: m128 },
  { name: "0145_retention.sql", sql: m129 },
  { name: "0200_jobs_events.sql", sql: m130 },
  { name: "0201_variable_secret_value_default.sql", sql: m131 },
  { name: "0202_outbox_publish_claim.sql", sql: m132 },
  { name: "0203_project_storage.sql", sql: m133 },
  { name: "0204_store_migrations.sql", sql: m134 },
  { name: "0205_record_sequence_backfill.sql", sql: m135 },
];
