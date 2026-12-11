//! Named signatures: the `[[signature]]` tables of the accounts file, edited in the settings
//! and chosen per identity (one for new mail, one for replies and forwards). An identity's
//! signature written inline before signatures had names becomes a named one on load.

use crate::config::Config;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_protocol::Signature;

impl<C: Connector> Engine<C> {
    /// Takes the named signatures (`[[signature]]` of the accounts file).
    #[must_use]
    pub fn with_signatures(self, signatures: Vec<Signature>) -> Self {
        self.user_settings().signatures = signatures;
        self
    }

    /// The named signatures, in their order.
    pub fn signatures(&self) -> Vec<Signature> {
        self.user_snapshot().signatures
    }

    /// Replaces the named signatures and saves them; a new one (without an id) gets one. Each
    /// needs a name of its own and some text. Identities that used a removed signature have
    /// none from now on. Returns the signatures as saved.
    pub async fn set_signatures(
        &self,
        signatures: Vec<Signature>,
    ) -> Result<Vec<Signature>, Error> {
        let old = {
            let mut user = self.user_settings();
            // Ids of removed signatures are not given again: an identity still naming one
            // (cleared below) must not get another signature.
            let checked = checked_signatures(&signatures, &user.signatures)?;
            let old = user.clone();
            for identity in &mut user.identities {
                for choice in [
                    &mut identity.new_mail_signature,
                    &mut identity.reply_signature,
                ] {
                    if choice
                        .as_ref()
                        .is_some_and(|id| !checked.iter().any(|signature| &signature.id == id))
                    {
                        *choice = None;
                    }
                }
            }
            user.signatures = checked;
            old
        };
        self.save_or_restore(old).await?;
        Ok(self.signatures())
    }
}

/// `signatures` as they are saved: names trimmed and unique (ignoring case), text without
/// trailing space and not empty, ids kept and new ones given (none that `before` has).
fn checked_signatures(
    signatures: &[Signature],
    before: &[Signature],
) -> Result<Vec<Signature>, Error> {
    let mut checked: Vec<Signature> = Vec::with_capacity(signatures.len());
    for signature in signatures {
        let name = signature.name.trim();
        if name.is_empty() {
            return Err(invalid("every signature needs a name"));
        }
        if name.chars().any(char::is_control) {
            return Err(invalid("a signature name is one line"));
        }
        if signature.text.trim().is_empty() {
            return Err(Error::InvalidSettings(format!(
                "the signature “{name}” has no text"
            )));
        }
        if checked
            .iter()
            .any(|other| other.name.to_lowercase() == name.to_lowercase())
        {
            return Err(Error::InvalidSettings(format!(
                "there are two signatures named “{name}”"
            )));
        }
        if !signature.id.is_empty() && checked.iter().any(|other| other.id == signature.id) {
            return Err(invalid("two signatures have the same id"));
        }
        checked.push(Signature {
            id: signature.id.clone(),
            name: name.to_owned(),
            text: signature.text.trim_end().to_owned(),
        });
    }
    give_ids(&mut checked, before);
    Ok(checked)
}

fn invalid(message: &str) -> Error {
    Error::InvalidSettings(message.to_owned())
}

/// Gives each signature without an id one that neither another one nor `also_taken` has.
fn give_ids(signatures: &mut [Signature], also_taken: &[Signature]) {
    for index in 0..signatures.len() {
        if signatures[index].id.is_empty() {
            let id = fresh_id(signatures, also_taken);
            signatures[index].id = id;
        }
    }
}

/// The first of `s1`, `s2`, … no signature has.
fn fresh_id(signatures: &[Signature], also_taken: &[Signature]) -> String {
    // One more number than there are signatures: one of them is free.
    let count = signatures.len() + also_taken.len() + 1;
    (1..=count)
        .map(|number| format!("s{number}"))
        .find(|id| {
            !signatures
                .iter()
                .chain(also_taken)
                .any(|signature| &signature.id == id)
        })
        .unwrap_or_default()
}

/// `name`, or `name (2)`, `name (3)`, … whichever no signature has yet.
fn unique_name(signatures: &[Signature], name: &str) -> String {
    let taken = |candidate: &str| {
        signatures
            .iter()
            .any(|signature| signature.name.to_lowercase() == candidate.to_lowercase())
    };
    if !taken(name) {
        return name.to_owned();
    }
    (2..=signatures.len() + 2)
        .map(|number| format!("{name} ({number})"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_default()
}

/// Moves the inline signature of each identity (`signature = "…"` of an `[[identity]]`, from
/// before signatures had names) into a named signature, which the identity then uses for new
/// mail and answers (unless it already chose others). Identities with the same text share one,
/// named after the first one's address. Signatures without an id get one. True if anything
/// changed, so the file is worth writing back.
pub(crate) fn adopt_inline_signatures(config: &mut Config) -> bool {
    let mut changed = config
        .signatures
        .iter()
        .any(|signature| signature.id.is_empty());
    give_ids(&mut config.signatures, &[]);
    for index in 0..config.identities.len() {
        let Some(text) = config.identities[index].signature.take() else {
            continue;
        };
        changed = true;
        let text = text.trim_end().to_owned();
        if text.trim().is_empty() {
            continue;
        }
        let existing = config
            .signatures
            .iter()
            .find(|signature| signature.text == text)
            .map(|signature| signature.id.clone());
        let id = if let Some(existing) = existing {
            existing
        } else {
            let name = unique_name(&config.signatures, &config.identities[index].email);
            let id = fresh_id(&config.signatures, &[]);
            config.signatures.push(Signature {
                id: id.clone(),
                name,
                text,
            });
            id
        };
        let identity = &mut config.identities[index];
        identity
            .new_mail_signature
            .get_or_insert_with(|| id.clone());
        identity.reply_signature.get_or_insert(id);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::IdentityConfig;
    use hermod_core::AccountId;

    fn signature(id: &str, name: &str, text: &str) -> Signature {
        Signature {
            id: id.to_owned(),
            name: name.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn new_signatures_get_free_ids_and_bad_ones_are_refused() {
        let removed = [signature("s2", "Gone", "Old")];
        let checked = checked_signatures(
            &[
                signature("", " Work ", "Ada\nExample Ltd\n\n"),
                signature("s1", "Short", "Ada"),
            ],
            &removed,
        )
        .unwrap();
        assert_eq!(checked[0], signature("s3", "Work", "Ada\nExample Ltd"));
        assert_eq!(checked[1], signature("s1", "Short", "Ada"));
        for bad in [
            vec![signature("", " ", "Ada")],
            vec![signature("", "Work", " \n ")],
            vec![signature("", "Work", "A"), signature("", "work", "B")],
            vec![signature("x", "A", "A"), signature("x", "B", "B")],
            vec![signature("", "Two\nlines", "A")],
        ] {
            let error = checked_signatures(&bad, &[]).unwrap_err();
            assert!(matches!(error, Error::InvalidSettings(_)), "{error}");
        }
    }

    #[test]
    fn names_stay_unique() {
        let signatures = [signature("s1", "ada@example.org", "A")];
        assert_eq!(unique_name(&signatures, "bo@example.org"), "bo@example.org");
        assert_eq!(
            unique_name(&signatures, "Ada@example.org"),
            "Ada@example.org (2)"
        );
    }

    fn inline(email: &str, signature: Option<&str>) -> IdentityConfig {
        IdentityConfig {
            account: AccountId::new("work").unwrap(),
            name: None,
            email: email.to_owned(),
            signature: signature.map(str::to_owned),
            new_mail_signature: None,
            reply_signature: None,
            default: false,
        }
    }

    #[test]
    fn inline_signatures_become_named_ones() {
        let mut config = Config {
            signatures: vec![signature("", "Old", "Kept")],
            identities: vec![
                inline("ada@example.org", Some("Ada\n*Example* Ltd\n")),
                inline("sales@example.org", Some("Ada\n*Example* Ltd")),
                inline("blank@example.org", Some("  \n")),
                inline("none@example.org", None),
            ],
            ..Config::default()
        };
        assert!(adopt_inline_signatures(&mut config));
        assert_eq!(
            config.signatures,
            [
                signature("s1", "Old", "Kept"),
                signature("s2", "ada@example.org", "Ada\n*Example* Ltd"),
            ]
        );
        for shared in &config.identities[..2] {
            assert_eq!(shared.new_mail_signature.as_deref(), Some("s2"));
            assert_eq!(shared.reply_signature.as_deref(), Some("s2"));
        }
        for without in &config.identities[2..] {
            assert_eq!(without.new_mail_signature, None);
        }
        assert!(
            config
                .identities
                .iter()
                .all(|identity| identity.signature.is_none())
        );
        // Done once: nothing is left to move.
        assert!(!adopt_inline_signatures(&mut config));
    }

    #[test]
    fn an_identity_keeps_the_signatures_it_chose() {
        let mut chosen = inline("ada@example.org", Some("Ada"));
        chosen.reply_signature = Some("s9".to_owned());
        let mut config = Config {
            identities: vec![chosen],
            ..Config::default()
        };
        assert!(adopt_inline_signatures(&mut config));
        let identity = &config.identities[0];
        assert_eq!(identity.new_mail_signature.as_deref(), Some("s1"));
        assert_eq!(identity.reply_signature.as_deref(), Some("s9"));
        assert_eq!(
            config.signatures,
            [signature("s1", "ada@example.org", "Ada")]
        );
    }
}
