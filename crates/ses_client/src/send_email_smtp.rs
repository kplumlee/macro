//! SMTP delivery. Plaintext to a local Mailpit sink for local mode, and
//! authenticated STARTTLS to a real submission server (such as Stalwart) when
//! system mail is configured to relay through SMTP instead of SES.

use anyhow::{Context, Result};
use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

/// Send an HTML email over plaintext SMTP (no TLS/auth — Mailpit accepts any).
pub async fn send_email_smtp(
    host: &str,
    port: u16,
    from_email: &str,
    to_email: &str,
    subject: &str,
    content: &str,
) -> Result<()> {
    let from = mailbox(from_email).context("parsing from address")?;
    let to = mailbox(to_email).context("parsing to address")?;

    let email = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(ContentType::TEXT_HTML)
        .body(content.to_string())
        .context("building SMTP message")?;

    let mailer: AsyncSmtpTransport<Tokio1Executor> =
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(port)
            .build();

    mailer.send(email).await.context("sending via SMTP")?;
    Ok(())
}

/// Send an HTML email over authenticated STARTTLS SMTP (e.g. Stalwart
/// submission on :587/:5587). Credentials come from configuration; they are
/// never logged.
#[allow(clippy::too_many_arguments)]
pub async fn send_email_smtp_auth(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    from_email: &str,
    to_email: &str,
    subject: &str,
    content: &str,
) -> Result<()> {
    let from = mailbox(from_email).context("parsing from address")?;
    let to = mailbox(to_email).context("parsing to address")?;

    let email = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(ContentType::TEXT_HTML)
        .body(content.to_string())
        .context("building SMTP message")?;

    // `relay` negotiates STARTTLS and verifies the server certificate.
    let mailer: AsyncSmtpTransport<Tokio1Executor> =
        AsyncSmtpTransport::<Tokio1Executor>::relay(host)
            .context("configuring SMTP relay")?
            .port(port)
            .credentials(Credentials::new(username.to_string(), password.to_string()))
            .build();

    mailer
        .send(email)
        .await
        .context("sending via authenticated SMTP")?;
    Ok(())
}

fn mailbox(email: &str) -> Result<Mailbox> {
    let address: Address = email
        .parse()
        .with_context(|| format!("invalid email '{email}'"))?;
    Ok(Mailbox::new(None, address))
}
