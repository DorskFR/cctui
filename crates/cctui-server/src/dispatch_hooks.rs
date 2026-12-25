//! Dispatch hooks forwarded to the account functions.

#[macro_export]
macro_rules! impl_dispatch_account_resolution {
    ($host:ty) => {
        const _: () = {
            use ::cctui_server_accounts::account_resolve::{self, AccountRef, Bound, ResolveError};
            use ::cctui_server_accounts::gateway::Family;
            use ::std::collections::{HashMap, HashSet};
            use ::uuid::Uuid;

            impl ::cctui_server_dispatch::hooks::DispatchAccountResolution for $host {
                async fn in_flight_by_provider(&self, providers: &[Uuid]) -> HashMap<Uuid, u32> {
                    account_resolve::in_flight_by_provider(self, providers).await
                }
                async fn needing_reauth(&self, providers: &[Uuid]) -> HashSet<Uuid> {
                    account_resolve::needing_reauth(self, providers).await
                }
                async fn resolve_account_or_pool(
                    &self,
                    user_id: Uuid,
                    family: Family,
                    model: Option<&str>,
                    name: &str,
                ) -> Result<Bound, ResolveError> {
                    account_resolve::resolve_account_or_pool(self, user_id, family, model, name)
                        .await
                }
                async fn resolve_pool(
                    &self,
                    user_id: Uuid,
                    family: Family,
                    model: Option<&str>,
                    pool_name: &str,
                ) -> Result<(AccountRef, Uuid), ResolveError> {
                    account_resolve::resolve_pool(self, user_id, family, model, pool_name).await
                }
                async fn resolve_pool_by_id(
                    &self,
                    user_id: Uuid,
                    family: Family,
                    model: Option<&str>,
                    pool_id: Uuid,
                ) -> Result<(AccountRef, Uuid), ResolveError> {
                    account_resolve::resolve_pool_by_id(self, user_id, family, model, pool_id).await
                }
                async fn stamp_pool(&self, session_id: &str, pool_id: Uuid) {
                    account_resolve::stamp_pool(self, session_id, pool_id).await;
                }
            }
        };
    };
}

#[macro_export]
macro_rules! impl_dispatch_mint {
    ($host:ty) => {
        const _: () = {
            use ::cctui_server_accounts::gateway::Family;
            use ::cctui_server_accounts::gateway::mint::{self, MintSessionEnvError, ProviderRow};
            use ::std::collections::BTreeMap;
            use ::uuid::Uuid;

            impl ::cctui_server_dispatch::hooks::DispatchMint for $host {
                async fn account_provider_rows(
                    &self,
                    user_id: Uuid,
                    account_name: &str,
                ) -> Result<Option<Vec<ProviderRow>>, ::sqlx::Error> {
                    mint::account_provider_rows(self, user_id, account_name).await
                }
                async fn acting_user(&self, session_id: &str, known: Option<Uuid>) -> Option<Uuid> {
                    mint::acting_user(self, session_id, known).await
                }
                async fn flip_model_redirect(
                    &self,
                    user_id: Uuid,
                    provider_row_id: Uuid,
                    family: Family,
                    requested: &str,
                ) -> String {
                    mint::flip_model_redirect(self, user_id, provider_row_id, family, requested)
                        .await
                }
                async fn mint_session_env(
                    &self,
                    user_id: Uuid,
                    account_name: &str,
                    family: Family,
                    session_id: &str,
                ) -> Result<BTreeMap<String, String>, MintSessionEnvError> {
                    mint::mint_session_env(self, user_id, account_name, family, session_id).await
                }
                async fn mint_session_env_all_families(
                    &self,
                    user_id: Uuid,
                    account_name: &str,
                    primary: Family,
                    session_id: &str,
                ) -> Result<BTreeMap<String, String>, MintSessionEnvError> {
                    mint::mint_session_env_all_families(
                        self,
                        user_id,
                        account_name,
                        primary,
                        session_id,
                    )
                    .await
                }
                async fn mint_session_env_for_account(
                    &self,
                    provider_id: Uuid,
                    session_id: &str,
                ) -> Result<Option<BTreeMap<String, String>>, ::sqlx::Error> {
                    mint::mint_session_env_for_account(self, provider_id, session_id).await
                }
                async fn resolve_account_model(
                    &self,
                    user_id: Uuid,
                    account_name: &str,
                    family: Family,
                    model: &str,
                ) -> String {
                    mint::resolve_account_model(self, user_id, account_name, family, model).await
                }
                async fn resolve_session_settings(
                    &self,
                    session_id: &str,
                ) -> Option<::serde_json::Value> {
                    mint::resolve_session_settings(self, session_id).await
                }
            }
        };
    };
}

#[macro_export]
macro_rules! impl_dispatch_usage {
    ($host:ty) => {
        const _: () = {
            use ::cctui_server_accounts::gateway::{credentials, usage};
            use ::uuid::Uuid;

            impl ::cctui_server_dispatch::hooks::DispatchUsage for $host {
                async fn reload_account(
                    &self,
                    id: Uuid,
                ) -> Option<::cctui_server_accounts::gateway::credentials::Account> {
                    credentials::reload_account(self, id).await
                }
                async fn session_spend_usd(
                    &self,
                    account_id: Uuid,
                    session_id: &str,
                ) -> Option<f64> {
                    usage::session_spend_usd(self, account_id, session_id).await
                }
                async fn usage_for_soft_limit(
                    &self,
                    account_id: Uuid,
                ) -> Option<::serde_json::Value> {
                    usage::usage_for_soft_limit(self, account_id).await
                }
            }
        };
    };
}

#[macro_export]
macro_rules! impl_dispatch_account_store {
    ($host:ty, $pool:ident) => {
        const _: () = {
            use ::cctui_proto::hook_policy::{HookPolicy, HookRule, SessionHookPolicy};
            use ::cctui_server_accounts::hook_policy::{self, PolicyError};
            use ::cctui_server_accounts::store::{account_pools, account_redirects};
            use ::uuid::Uuid;

            impl ::cctui_server_dispatch::hooks::DispatchAccountStore for $host {
                async fn account_rules(
                    &self,
                    session_id: &str,
                ) -> Result<Vec<HookRule>, ::sqlx::Error> {
                    hook_policy::account_rules(&self.$pool, session_id).await
                }
                async fn for_child(
                    &self,
                    parent_session_id: &str,
                    additions: Vec<HookRule>,
                ) -> Result<HookPolicy, PolicyError> {
                    hook_policy::for_child(&self.$pool, parent_session_id, additions).await
                }
                async fn for_dispatch(
                    &self,
                    session_id: &str,
                    adapter: &str,
                    payload: &mut ::serde_json::Value,
                ) -> Result<(), PolicyError> {
                    hook_policy::for_dispatch(&self.$pool, session_id, adapter, payload).await
                }
                async fn record_hook_policy(
                    &self,
                    command: Uuid,
                    carried: &SessionHookPolicy,
                ) -> Result<(), ::sqlx::Error> {
                    hook_policy::record(&self.$pool, command, carried).await
                }
                async fn account_pool_by_name(
                    &self,
                    user_id: Uuid,
                    name: &str,
                ) -> Result<Option<::cctui_proto::api::account_pools::AccountPool>, ::sqlx::Error>
                {
                    account_pools::by_name(&self.$pool, user_id, name).await
                }
                async fn live_for_launch(
                    &self,
                    user_id: Uuid,
                ) -> Result<
                    Vec<::cctui_proto::api::account_redirects::AccountRedirect>,
                    ::sqlx::Error,
                > {
                    account_redirects::live_for_launch(&self.$pool, user_id).await
                }
            }
        };
    };
}
