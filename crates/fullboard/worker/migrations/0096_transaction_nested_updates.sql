ALTER TABLE platform_transaction_nested_specs
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'create' CHECK (kind IN ('create','update'));
