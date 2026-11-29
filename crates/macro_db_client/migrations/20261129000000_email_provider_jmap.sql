-- Additive: registers the JMAP (Stalwart) provider on the email provider
-- enum. Old GMAIL/OUTLOOK readers and writers are unaffected.
ALTER TYPE email_user_provider_enum ADD VALUE IF NOT EXISTS 'JMAP';
