//! Domain authentication of received mail for the reader: DKIM signatures and DMARC alignment
//! checked by Hermod over the stored bytes (DNS lookups), and the `Authentication-Results` of
//! the user's own receiving server. This is about the sending domain, not the person: it is
//! shown apart from the `OpenPGP` and S/MIME verdict.

use serde::{Deserialize, Serialize};

/// The result of one DKIM signature (RFC 8601 result names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DkimOutcome {
    Pass,
    /// The signature does not match (also a changed body): the message was changed, or it is
    /// forged.
    Fail,
    /// The signature could not be evaluated (malformed, expired, unsupported).
    Neutral,
    /// The key could not be fetched for now.
    TempError,
    /// The key is gone or unusable (often rotated since).
    PermError,
}

/// One `DKIM-Signature` of a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DkimSignatureResult {
    /// The signing domain (`d=`).
    pub domain: String,
    /// The signing domain is the From domain or one below it: this signature speaks for the
    /// sender's domain.
    #[serde(default)]
    pub aligned: bool,
    pub outcome: DkimOutcome,
    /// Why it did not pass, for people.
    #[serde(default)]
    pub reason: Option<String>,
    /// The signature was not evaluated because its expiry (`x=`) lay before the time of the
    /// check (outcome [`DkimOutcome::Neutral`]). Expiry is judged before the body and the
    /// cryptographic signature, so this says nothing about whether the signature was ever
    /// valid: anyone can add one with a past expiry. Results stored before this was kept
    /// lack it; the engine marks them when it reads them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
    /// When an [`expired`](Self::expired) signature expired (Unix seconds), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_on: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DmarcOutcome {
    Pass,
    Fail,
    TempError,
    PermError,
    /// The From domain publishes no DMARC policy.
    None,
}

/// What the From domain asks receivers to do with failing mail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DmarcPolicy {
    #[default]
    None,
    Quarantine,
    Reject,
}

/// DMARC for the From domain, from Hermod's DKIM results (SPF needs the connecting IP, which a
/// mail client does not know: only aligned DKIM can pass).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmarcSummary {
    /// The From domain.
    pub domain: String,
    pub outcome: DmarcOutcome,
    pub policy: DmarcPolicy,
}

/// What Hermod's own check found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCheck {
    pub signatures: Vec<DkimSignatureResult>,
    pub dmarc: Option<DmarcSummary>,
}

impl DomainCheck {
    /// Whether the check verifies the `From` domain: DMARC `pass` where the domain publishes a
    /// DMARC record (which alone knows whether a subdomain's signature aligns, `adkim`), else a
    /// passing DKIM signature by exactly the `From` domain.
    pub fn verifies_sender(&self) -> bool {
        self.dmarc
            .as_ref()
            .is_some_and(|dmarc| match dmarc.outcome {
                DmarcOutcome::None => self.signatures.iter().any(|signature| {
                    signature.outcome == DkimOutcome::Pass && signature.domain == dmarc.domain
                }),
                outcome => outcome == DmarcOutcome::Pass,
            })
    }

    /// Whether DMARC fails although signatures aligned with the `From` domain are there, all
    /// of them [`expired`](DkimSignatureResult::expired): none of them could be evaluated.
    /// Only explains the failure; the verdict stays a failure, since an expired signature was
    /// never checked and may be forged.
    pub fn dmarc_fails_on_expiry(&self) -> bool {
        let mut aligned = self
            .signatures
            .iter()
            .filter(|signature| signature.aligned)
            .peekable();
        self.dmarc
            .as_ref()
            .is_some_and(|dmarc| dmarc.outcome == DmarcOutcome::Fail)
            && aligned.peek().is_some()
            && aligned.all(|signature| signature.expired)
    }
}

/// Where Hermod's own DKIM/DMARC check of a message stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum DomainVerification {
    /// Turned off in the account's settings (no DNS lookups).
    #[default]
    Off,
    /// Not checked yet: the reader asks for it and shows "checking…" meanwhile.
    Pending,
    Checked {
        check: DomainCheck,
    },
    /// The check could not run (DNS unreachable, timeout); tried again next time.
    Failed {
        reason: String,
    },
}

/// The `Authentication-Results` the user's own receiving server added (RFC 8601); results
/// claimed by any other server are never shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerAuthentication {
    pub authserv_id: String,
    #[serde(default)]
    pub spf: Option<String>,
    #[serde(default)]
    pub dkim: Option<String>,
    #[serde(default)]
    pub dmarc: Option<String>,
}

/// Domain authentication of a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageAuthentication {
    pub verification: DomainVerification,
    #[serde(default)]
    pub server: Option<ServerAuthentication>,
    /// Every `From` address is one of the user's own (outside Sent and Drafts, whose mail is
    /// not checked at all): the reader shows Hermod's check only when it does not verify the
    /// sender ([`DomainCheck::verifies_sender`]), so a forgery of the user's own address still
    /// shows, and the user's genuine mail carries no chip.
    #[serde(default)]
    pub own_sender: bool,
}
