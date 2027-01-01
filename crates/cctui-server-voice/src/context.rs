use std::future::Future;

use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;
use uuid::Uuid;

use crate::desk::Named;
use crate::engine::{Delivery, Heir, OnItsWay};
use crate::speech::{SpeechClient, SpeechConfig};

/// The session and settings paths voice shares with the rest of the host.
pub trait VoiceContext: KernelContext {
    fn authorize_reply(
        &self,
        ctx: &AuthContext,
        session_id: &str,
    ) -> impl Future<Output = Result<(), AppError>> + Send;
    /// Sends a spoken message, by the rules of a typed one: past its threshold
    /// a session goes on in a follow-up, which gets the message instead. An app
    /// lent to the session acts on it only when it is surely the user's `own`.
    fn voice_reply(
        &self,
        ctx: &AuthContext,
        session_id: &str,
        content: String,
        own: bool,
    ) -> impl Future<Output = Result<Delivery, AppError>> + Send;
    /// The spoken messages of `ctx` that no machine has confirmed yet.
    fn voice_on_their_way(&self, ctx: &AuthContext) -> impl Future<Output = Vec<OnItsWay>> + Send;
    /// A stop word said over a reply, which goes to no session.
    fn voice_said_stop(&self, ctx: &AuthContext, word: &str) -> impl Future<Output = ()> + Send;
    /// The app that would act on `content`, said to this session, were it surely
    /// the user's own.
    fn voice_lost_on(
        &self,
        ctx: &AuthContext,
        session_id: &str,
        content: &str,
    ) -> impl Future<Output = Option<String>> + Send;
    /// Something else said over a reply, which goes to no session: what is lent
    /// hears that something was said. The app that would have acted on it.
    fn voice_said_over(
        &self,
        ctx: &AuthContext,
        content: &str,
    ) -> impl Future<Output = Option<String>> + Send;
    fn dispatch_interrupt(
        &self,
        session_id: &str,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Uuid, AppError>> + Send;
    /// The sessions of `ctx` a message can reach, most recent first.
    fn voice_roster(
        &self,
        ctx: &AuthContext,
    ) -> impl Future<Output = Result<Vec<Named>, AppError>> + Send;
    /// The plan (`true`) or question a session waits with, which a message
    /// closes.
    fn voice_open_prompt(&self, session_id: &str) -> impl Future<Output = Option<bool>> + Send;
    /// Whether the agent of this session is at work.
    fn voice_in_turn(&self, session_id: &str) -> impl Future<Output = bool> + Send;
    /// The newest session that continues this one after a follow-up.
    fn voice_heir(&self, session_id: &str) -> impl Future<Output = Option<Heir>> + Send;
    fn set_daemon_text_watch(
        &self,
        session_id: &str,
        watch: bool,
    ) -> impl Future<Output = ()> + Send;
    fn read_speech(
        &self,
    ) -> impl Future<Output = Result<(SpeechConfig, Option<String>), AppError>> + Send;
    fn speech_client(&self) -> impl Future<Output = Result<SpeechClient, AppError>> + Send;
}
