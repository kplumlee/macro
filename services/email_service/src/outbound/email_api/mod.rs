//! Email API infrastructure adapters.

mod gmail_gate;
mod jmap;
mod jmap_gateway;
mod microsoft;
mod projection_attachments;
mod token_source;

pub use email_api_client::outbound::microsoft_gate::RedisMicrosoftRequestGate;
pub use gmail_gate::{RateBudget, RedisGmailRequestGate};
pub use jmap::{JmapApi, JmapTokenSource, jmap_api};
pub use jmap_gateway::JmapMailboxGateway;
pub use projection_attachments::{GmailMailboxGateway, ProviderMailboxAttachments};
pub use microsoft::{MicrosoftCredentialsClient, ProviderMailboxGateway};
pub use token_source::{EmailServiceTokenSource, StaticTokenSource};

use email_api_client::GmailApiClientRepository;
use email_api_client::domain::service::EmailApiClientServiceImpl;

/// Gmail API service composed with email-service infrastructure adapters.
pub type GmailApi = EmailApiClientServiceImpl<
    GmailApiClientRepository,
    EmailServiceTokenSource,
    RedisGmailRequestGate,
>;
