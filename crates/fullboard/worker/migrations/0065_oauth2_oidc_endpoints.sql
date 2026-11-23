ALTER TABLE platform_oauth2_flows
ADD COLUMN sealed_oidc_endpoints TEXT CHECK (sealed_oidc_endpoints IS NULL OR json_type(sealed_oidc_endpoints)='object');
