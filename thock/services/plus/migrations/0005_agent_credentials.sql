-- Credentials that open the Thock Agent and nothing else (spec:
-- thock/specs/v65-vault-owner.md §7.8), one per computer the account's owner
-- allows. They live apart from users and devices on purpose: every other
-- route looks its caller up there, so it can't accept one of these.

create table agent_credentials (
    id text primary key,
    user_id text not null references users (id),
    -- What the owner calls the computer; shown back to the owner only.
    name text not null,
    -- Null once the credential was ended but its gateway key could not be
    -- deleted yet: it opens nothing, and the row waits for a retry.
    credential_hash text unique,
    -- Its own budget-capped key, minted on first use; an empty hash means
    -- there is none. Spend above the baseline counts against the account's
    -- one allowance, like the desk's and the phone's.
    gateway_key_hash text not null default '',
    gateway_key_secret text not null default '',
    gateway_limit_usd double precision not null default 0,
    usage_baseline_usd double precision not null default 0,
    created_at timestamptz not null,
    last_used_at timestamptz
);

create index agent_credentials_user_id on agent_credentials (user_id);

alter table agent_credentials enable row level security;
