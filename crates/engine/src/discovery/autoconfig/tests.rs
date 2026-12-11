//! The autoconfig parser with real-looking files and with hostile ones.

use super::*;

fn address() -> MailAddress {
    MailAddress {
        local: "ada".to_owned(),
        domain: "example.com".to_owned(),
    }
}

const FULL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- a comment -->
<clientConfig version="1.1">
  <emailProvider id="example.com">
    <domain>example.com</domain>
    <domain>Example.NET</domain>
    <displayName>Example Mail &amp; More</displayName>
    <displayShortName>Example</displayShortName>
    <incomingServer type="imap">
      <hostname>IMAP.example.com</hostname>
      <port>993</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>OAuth2</authentication>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <incomingServer type="pop3">
      <hostname>pop.example.com</hostname>
      <port>110</port>
      <socketType>STARTTLS</socketType>
      <username>%EMAILLOCALPART%</username>
    </incomingServer>
    <incomingServer type="exchange">
      <hostname>ews.example.com</hostname>
      <port>443</port>
      <socketType>SSL</socketType>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>smtp.example.com</hostname>
      <port>587</port>
      <socketType>STARTTLS</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>OAuth2</authentication>
    </outgoingServer>
    <documentation url="https://example.com/help"><descr lang="en">Help</descr></documentation>
  </emailProvider>
  <addressBook type="carddav">
    <username>%EMAILADDRESS%</username>
    <serverURL><![CDATA[https://dav.example.com/remote.php/dav]]></serverURL>
  </addressBook>
</clientConfig>"#;

#[test]
fn a_full_file_is_read() {
    let config = parse(FULL.as_bytes()).unwrap();
    assert_eq!(config.name.as_deref(), Some("Example Mail & More"));
    assert_eq!(config.domains, ["example.com", "example.net"]);
    assert_eq!(config.incoming.len(), 2, "the Exchange entry is dropped");
    let imap = &config.incoming[0];
    assert_eq!(imap.protocol, MailProtocol::Imap);
    assert_eq!(imap.host, "imap.example.com");
    assert_eq!(imap.port, 993);
    assert_eq!(imap.socket, Socket::Tls);
    assert_eq!(imap.username.as_deref(), Some("%EMAILADDRESS%"));
    assert_eq!(
        imap.authentication,
        Authentication {
            password: true,
            oauth2: true
        }
    );
    let pop = &config.incoming[1];
    assert_eq!(pop.socket, Socket::StartTls);
    assert!(
        pop.authentication.password,
        "no <authentication> means a password"
    );
    let smtp = &config.outgoing[0];
    assert_eq!(
        smtp.authentication,
        Authentication {
            password: false,
            oauth2: true
        }
    );
    assert_eq!(config.dav[0].url, "https://dav.example.com/remote.php/dav");
}

#[test]
fn a_doctype_is_refused_even_without_entities() {
    let with_entity = r#"<?xml version="1.0"?>
<!DOCTYPE clientConfig [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;&lol;&lol;">]>
<clientConfig><emailProvider><displayName>&lol2;</displayName></emailProvider></clientConfig>"#;
    assert_eq!(parse(with_entity.as_bytes()), Err(AutoconfigError::Dtd));
    let external = r#"<!DOCTYPE clientConfig SYSTEM "file:///etc/passwd"><clientConfig/>"#;
    assert_eq!(parse(external.as_bytes()), Err(AutoconfigError::Dtd));
}

#[test]
fn undefined_entities_are_refused_and_character_references_read() {
    let external = "<clientConfig><emailProvider><displayName>&xxe;</displayName></emailProvider></clientConfig>";
    assert_eq!(
        parse(external.as_bytes()),
        Err(AutoconfigError::Entity("xxe".to_owned()))
    );
    let characters = "<clientConfig><emailProvider><displayName>A&#38;B&#x21;</displayName></emailProvider></clientConfig>";
    assert_eq!(
        parse(characters.as_bytes()).unwrap().name.as_deref(),
        Some("A&B!")
    );
}

#[test]
fn other_documents_are_not_autoconfig_files() {
    for document in [
        "<html><body>Not here</body></html>",
        "",
        "just text",
        "<?xml version=\"1.0\"?>",
    ] {
        assert_eq!(
            parse(document.as_bytes()),
            Err(AutoconfigError::NotAutoconfig),
            "{document}"
        );
    }
    assert_eq!(parse(&[0xff, 0xfe, 0x00]), Err(AutoconfigError::Encoding));
    assert!(matches!(
        parse(b"<clientConfig><emailProvider></clientConfig>"),
        Err(AutoconfigError::Xml(_))
    ));
}

#[test]
fn deep_nesting_is_refused() {
    let document = format!(
        "<clientConfig>{}{}</clientConfig>",
        "<a>".repeat(100),
        "</a>".repeat(100)
    );
    assert_eq!(parse(document.as_bytes()), Err(AutoconfigError::TooDeep));
}

#[test]
fn entries_with_missing_or_wrong_fields_are_dropped() {
    let document = r#"<clientConfig><emailProvider>
        <incomingServer type="imap"><port>993</port><socketType>SSL</socketType></incomingServer>
        <incomingServer type="imap"><hostname>a.example.com</hostname><port>imap</port><socketType>SSL</socketType></incomingServer>
        <incomingServer type="imap"><hostname>b.example.com</hostname><port>70000</port><socketType>SSL</socketType></incomingServer>
        <incomingServer type="imap"><hostname>c.example.com</hostname><port>0</port><socketType>SSL</socketType></incomingServer>
        <incomingServer type="imap"><hostname>d.example.com</hostname><port>993</port><socketType>QUANTUM</socketType></incomingServer>
        <incomingServer type="imap"><hostname>e.example.com</hostname><port>993</port></incomingServer>
        <incomingServer><hostname>f.example.com</hostname><port>993</port><socketType>SSL</socketType></incomingServer>
        <incomingServer type="imap"><hostname>ok.example.com</hostname><port>143</port><socketType>plain</socketType></incomingServer>
    </emailProvider></clientConfig>"#;
    let config = parse(document.as_bytes()).unwrap();
    assert_eq!(config.incoming.len(), 1);
    assert_eq!(config.incoming[0].host, "ok.example.com");
    assert_eq!(config.incoming[0].socket, Socket::Plain);
}

#[test]
fn huge_fields_and_many_entries_are_capped() {
    let server = "<incomingServer type=\"imap\"><hostname>x.example.com</hostname><port>993</port><socketType>SSL</socketType></incomingServer>";
    let document = format!(
        "<clientConfig><emailProvider><displayName>{}</displayName>{}</emailProvider></clientConfig>",
        "n".repeat(100_000),
        server.repeat(1000)
    );
    let config = parse(document.as_bytes()).unwrap();
    assert_eq!(config.incoming.len(), MAX_SERVERS);
    assert!(config.name.unwrap_or_default().len() <= MAX_FIELD);
}

#[test]
fn placeholders_are_filled_in_and_others_refused() {
    let address = address();
    assert_eq!(
        substitute("%EMAILADDRESS%", &address).as_deref(),
        Some("ada@example.com")
    );
    assert_eq!(
        substitute("%EMAILLOCALPART%", &address).as_deref(),
        Some("ada")
    );
    assert_eq!(
        substitute("mail.%EMAILDOMAIN%", &address).as_deref(),
        Some("mail.example.com")
    );
    assert_eq!(substitute("plain", &address).as_deref(), Some("plain"));
    assert_eq!(substitute("%REALNAME%", &address), None);
    assert_eq!(substitute("%EMAILLOCALPART%%UNKNOWN%", &address), None);
    // A percent sign that is no placeholder stays.
    assert_eq!(substitute("100%", &address).as_deref(), Some("100%"));
    // Values are not substituted again.
    let tricky = MailAddress {
        local: "%EMAILDOMAIN%".to_owned(),
        domain: "example.com".to_owned(),
    };
    assert_eq!(
        substitute("%EMAILLOCALPART%", &tricky).as_deref(),
        Some("%EMAILDOMAIN%")
    );
}
