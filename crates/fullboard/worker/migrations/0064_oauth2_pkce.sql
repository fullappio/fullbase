ALTER TABLE platform_oauth2_flows
ADD COLUMN sealed_verifier TEXT CHECK (sealed_verifier IS NULL OR json_type(sealed_verifier)='object');
