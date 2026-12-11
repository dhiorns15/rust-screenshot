//! Places RSnip sends screenshots and recordings to ("destinations"), each set to push new items
//! by itself or only when asked. This holds what a destination is, how the list is kept, and what
//! counts as a complete one. The secrets (passwords, keys, webhook URLs) are not here: they live in
//! the system's credential store (see `secrets`), by the destination's id. Each kind's talking to
//! its server is in a module of its own.

mod custom;
mod discord;
mod dropbox;
mod ftps;
mod google_drive;
pub mod history;
mod immich;
mod oauth;
mod onedrive;
mod photoprism;
mod s3;
mod sftp;
mod slack;
mod smb;
mod webdav;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::gallery::env::Env;
use crate::options;

pub use oauth::Pkce;

/// One place to push to.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Destination {
    /// Short and unique; names the destination's secret in the credential store. Never changes.
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: Kind,
    /// New items are pushed as they're saved (otherwise only when chosen).
    pub auto: bool,
    /// When it was set to push automatically (Unix seconds); only what's saved after is pushed.
    pub auto_since: Option<u64>,
    /// Screenshots wider than this many pixels are shrunk to it on the way (the file stays as it is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
}

/// What kind of place it is, and what's needed to reach it apart from the secret.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Kind {
    /// A folder on a server over SSH. No secret: it uses the user's SSH keys and agent.
    Sftp {
        host: String,
        #[serde(default = "default_port")]
        port: u16,
        user: String,
        folder: String,
        #[serde(default)]
        public_url: String,
    },
    /// A WebDAV folder. Secret: the password.
    WebDav {
        /// The folder's address.
        url: String,
        user: String,
        #[serde(default)]
        public_url: String,
    },
    /// An S3-compatible bucket. Secret: the secret access key.
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        #[serde(default)]
        prefix: String,
        access_key: String,
        #[serde(default)]
        public_url: String,
    },
    /// A Discord channel's webhook. Secret: the webhook's address, as it has the token in it.
    Discord {},
    /// An Immich server. Secret: an API key.
    Immich { server: String },
    /// A Slack channel, posted to as the user's own Slack app. Secret: its bot token.
    Slack {
        /// The channel's ID ("C0123ABCDEF"), not its name.
        channel: String,
    },
    /// A PhotoPrism server. Secret: an app password.
    PhotoPrism {
        server: String,
        /// The album to put what's pushed in, by its title; empty for none.
        #[serde(default)]
        album: String,
    },
    /// A folder on an FTP server, over TLS. Secret: the password.
    Ftps {
        host: String,
        #[serde(default = "default_ftps_port")]
        port: u16,
        user: String,
        folder: String,
        #[serde(default)]
        public_url: String,
        /// The SHA-256 fingerprint of the server's certificate, when the user chose to trust it
        /// (a self-signed one); empty to go by the system's trusted authorities.
        #[serde(default)]
        trusted: String,
    },
    /// A folder on an SMB share (Windows file sharing, Samba, a NAS). Secret, if a user is given:
    /// its password.
    Smb {
        /// "\\nas\shots" or "//nas/shots".
        share: String,
        #[serde(default)]
        folder: String,
        /// Empty: as you are signed in to Windows, or a guest on Linux.
        #[serde(default)]
        user: String,
        #[serde(default)]
        public_url: String,
    },
    /// A folder in the user's Dropbox, through an app of their own. Secret: the refresh token that
    /// signing in gave (see `oauth`).
    Dropbox {
        /// The app's key, from its page at dropbox.com/developers.
        app_key: String,
        /// From the top of what the app may reach: its own folder, or the whole Dropbox.
        folder: String,
        /// Make a link to what's pushed.
        #[serde(default = "default_true")]
        share_link: bool,
    },
    /// A folder in the user's Google Drive, through RSnip's own Google app. Secret: the refresh
    /// token that signing in gave (see `oauth`).
    GoogleDrive {
        /// From the top of My Drive; made if it isn't there.
        folder: String,
        #[serde(default = "default_true")]
        share_link: bool,
        /// The folder's id, once a push has found or made it (see `Kind::learn`).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        folder_id: String,
    },
    /// A folder in RSnip's own folder of the user's OneDrive (`Apps/RSnip`), through RSnip's own
    /// Microsoft app. Secret: the refresh token, as signing in gave it or as Microsoft last
    /// replaced it (see `Saved`).
    OneDrive {
        /// In the app's folder; made if it isn't there.
        folder: String,
        #[serde(default = "default_true")]
        share_link: bool,
    },
    /// Any HTTP upload API, described as ShareX's custom uploaders are (see `custom`). Secret, if it
    /// needs one: a token, put wherever `{secret}` is written.
    Custom {
        url: String,
        #[serde(default)]
        method: String,
        /// The form field the file goes in; empty: the file is the whole body.
        #[serde(default)]
        file_field: String,
        /// Form fields, "name: value" a line.
        #[serde(default)]
        fields: String,
        /// Headers, "Name: value" a line.
        #[serde(default)]
        headers: String,
        /// Where the link is in the reply, e.g. "{json:data.url}".
        #[serde(default)]
        link: String,
    },
}

/// How a kind is signed in to (see `Kind::sign_in`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignIn {
    /// The browser opens the service's page, which shows a code to paste back into RSnip
    /// (Dropbox's, with PKCE).
    PasteCode,
    /// RSnip shows a code, which the user enters on the service's page, from any browser (RFC 8628).
    ShowCode,
}

/// The cryptography under RSnip's TLS and its random numbers: rustls's *ring* provider, which is
/// also what ureq and suppaftp are built with. rustls 0.23.48 deprecated it for having no
/// post-quantum key exchange; its replacement (aws-lc-rs) would be a change of all three at once,
/// so until that's done this is the one place that asks for it.
#[allow(deprecated)]
fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn default_port() -> u16 {
    22
}

fn default_ftps_port() -> u16 {
    21
}

fn default_true() -> bool {
    true
}

impl Kind {
    /// An empty one of each kind, in the order they're offered.
    pub const ALL: [fn() -> Kind; 13] = [Kind::sftp, Kind::webdav, Kind::s3, Kind::smb, Kind::ftps, Kind::dropbox, Kind::google_drive, Kind::onedrive, Kind::discord, Kind::slack, Kind::immich, Kind::photoprism, Kind::custom];

    pub fn sftp() -> Kind {
        Kind::Sftp { host: String::new(), port: default_port(), user: String::new(), folder: String::new(), public_url: String::new() }
    }

    pub fn webdav() -> Kind {
        Kind::WebDav { url: String::new(), user: String::new(), public_url: String::new() }
    }

    pub fn s3() -> Kind {
        Kind::S3 {
            endpoint: String::new(),
            region: String::new(),
            bucket: String::new(),
            prefix: String::new(),
            access_key: String::new(),
            public_url: String::new(),
        }
    }

    pub fn discord() -> Kind {
        Kind::Discord {}
    }

    pub fn immich() -> Kind {
        Kind::Immich { server: String::new() }
    }

    pub fn slack() -> Kind {
        Kind::Slack { channel: String::new() }
    }

    pub fn photoprism() -> Kind {
        Kind::PhotoPrism { server: String::new(), album: String::new() }
    }

    pub fn ftps() -> Kind {
        Kind::Ftps { host: String::new(), port: default_ftps_port(), user: String::new(), folder: String::new(), public_url: String::new(), trusted: String::new() }
    }

    pub fn dropbox() -> Kind {
        Kind::Dropbox { app_key: String::new(), folder: "/Screenshots".into(), share_link: true }
    }

    pub fn google_drive() -> Kind {
        Kind::GoogleDrive { folder: "Screenshots".into(), share_link: true, folder_id: String::new() }
    }

    pub fn onedrive() -> Kind {
        Kind::OneDrive { folder: "Screenshots".into(), share_link: true }
    }

    pub fn smb() -> Kind {
        Kind::Smb { share: String::new(), folder: String::new(), user: String::new(), public_url: String::new() }
    }

    pub fn custom() -> Kind {
        Kind::Custom {
            url: String::new(),
            method: "POST".into(),
            file_field: "file".into(),
            fields: String::new(),
            headers: String::new(),
            link: String::new(),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Kind::Sftp { .. } => "SFTP",
            Kind::WebDav { .. } => "WebDAV",
            Kind::S3 { .. } => "S3-compatible",
            Kind::Discord { .. } => "Discord",
            Kind::Immich { .. } => "Immich",
            Kind::Slack { .. } => "Slack",
            Kind::PhotoPrism { .. } => "PhotoPrism",
            Kind::Ftps { .. } => "FTPS",
            Kind::Smb { .. } => "SMB share",
            Kind::Dropbox { .. } => "Dropbox",
            Kind::GoogleDrive { .. } => "Google Drive",
            Kind::OneDrive { .. } => "OneDrive",
            Kind::Custom { .. } => "Custom uploader",
        }
    }

    /// What the secret is called, for kinds that have one.
    pub fn secret_label(&self) -> Option<&'static str> {
        match self {
            Kind::Sftp { .. } => None,
            Kind::WebDav { .. } => Some("Password"),
            Kind::S3 { .. } => Some("Secret access key"),
            Kind::Discord { .. } => Some("Webhook URL"),
            Kind::Immich { .. } => Some("API key"),
            Kind::Slack { .. } => Some("Bot token"),
            Kind::PhotoPrism { .. } => Some("App password"),
            Kind::Ftps { .. } => Some("Password"),
            Kind::Smb { .. } => Some("Password"),
            Kind::Dropbox { .. } | Kind::GoogleDrive { .. } | Kind::OneDrive { .. } => Some("Sign-in"),
            Kind::Custom { .. } => Some("Token"),
        }
    }

    /// The port, for kinds that have one.
    pub fn port_mut(&mut self) -> Option<&mut u16> {
        match self {
            Kind::Sftp { port, .. } | Kind::Ftps { port, .. } => Some(port),
            _ => None,
        }
    }

    /// Whether it can do without its secret: a custom uploader may need no token, and a share no
    /// password.
    pub fn secret_optional(&self) -> bool {
        matches!(self, Kind::Custom { .. } | Kind::Smb { .. })
    }

    /// How it's signed in to, for a kind whose secret comes of signing in rather than being typed.
    pub fn sign_in(&self) -> Option<SignIn> {
        match self {
            Kind::Dropbox { .. } => Some(SignIn::PasteCode),
            Kind::GoogleDrive { .. } | Kind::OneDrive { .. } => Some(SignIn::ShowCode),
            _ => None,
        }
    }

    /// Takes what a push learned about the place from `learned`, its kind as the push found it:
    /// Google Drive's folder's id, while it's still the same folder (else what was learned, of
    /// another folder, is forgotten).
    pub fn learn(&mut self, learned: &Kind) {
        if let Kind::GoogleDrive { folder, folder_id, .. } = self {
            *folder_id = match learned {
                Kind::GoogleDrive { folder: was, folder_id: id, .. } if was.trim() == folder.trim() => id.clone(),
                _ => String::new(),
            };
        }
    }

    /// Its section in docs/destinations.md ("smb-share"), named as GitHub names a heading's anchor.
    pub fn doc_anchor(&self) -> String {
        self.name().to_ascii_lowercase().replace(' ', "-")
    }

    /// What says where it is or who signs in there (addresses, hosts, users, folders, keys' ids),
    /// to keep out of a public report.
    pub fn private_words(&self) -> Vec<String> {
        let address = |url: &str| [url.trim().trim_end_matches('/').to_owned(), crate::http::host_of(url.trim()).to_owned()];
        let words: Vec<String> = match self {
            Kind::Sftp { host, user, folder, public_url, .. } | Kind::Ftps { host, user, folder, public_url, .. } => {
                [host.clone(), user.clone(), folder.clone()].into_iter().chain(address(public_url)).collect()
            }
            Kind::WebDav { url, user, public_url } => address(url).into_iter().chain(address(public_url)).chain([user.clone()]).collect(),
            Kind::S3 { endpoint, bucket, prefix, access_key, public_url, .. } => {
                address(endpoint).into_iter().chain(address(public_url)).chain([bucket.clone(), prefix.clone(), access_key.clone()]).collect()
            }
            Kind::Smb { share, folder, user, public_url } => {
                let (server, name, _) = smb::parse(share, "").unwrap_or_default();
                [share.clone(), server, name, folder.clone(), user.clone()].into_iter().chain(address(public_url)).collect()
            }
            Kind::Discord {} => Vec::new(),
            Kind::Slack { channel } => vec![channel.clone()],
            Kind::Immich { server } => address(server).into(),
            Kind::PhotoPrism { server, album } => address(server).into_iter().chain([album.clone()]).collect(),
            Kind::Dropbox { app_key, folder, .. } => vec![app_key.clone(), folder.clone()],
            Kind::GoogleDrive { folder, folder_id, .. } => vec![folder.clone(), folder_id.clone()],
            Kind::OneDrive { folder, .. } => vec![folder.clone()],
            Kind::Custom { url, .. } => address(url).into(),
        };
        words.into_iter().map(|w| w.trim().to_owned()).filter(|w| !w.is_empty()).collect()
    }

    /// Where it is, for showing in a list; never the secret.
    pub fn target(&self) -> String {
        match self {
            Kind::Sftp { host, user, folder, .. } => {
                let at = if user.is_empty() { host.clone() } else { format!("{user}@{host}") };
                if folder.is_empty() { at } else { format!("{at}:{folder}") }
            }
            Kind::WebDav { url, .. } => url.clone(),
            Kind::S3 { endpoint, bucket, prefix, .. } => {
                let prefix = prefix.trim_matches('/');
                if prefix.is_empty() { format!("{bucket} on {endpoint}") } else { format!("{bucket}/{prefix} on {endpoint}") }
            }
            Kind::Discord { .. } => String::new(),
            Kind::Immich { server } => server.clone(),
            Kind::Slack { channel } => channel.clone(),
            Kind::PhotoPrism { server, .. } => server.clone(),
            Kind::Ftps { host, user, folder, .. } => format!("{user}@{host}{}{folder}", if folder.is_empty() { "" } else { ":" }),
            Kind::Smb { share, folder, .. } => {
                let folder = folder.trim_matches(['/', '\\']);
                if folder.is_empty() { share.clone() } else { format!("{share}, {folder}") }
            }
            Kind::Dropbox { folder, .. } => {
                let folder = folder.trim();
                if folder.is_empty() { "/".to_owned() } else { folder.to_owned() }
            }
            Kind::GoogleDrive { folder, .. } => {
                let folder = folder.trim();
                if folder.is_empty() { "My Drive".to_owned() } else { folder.to_owned() }
            }
            Kind::OneDrive { folder, .. } => {
                let folder = folder.trim().trim_matches(['/', '\\']);
                if folder.is_empty() { "Apps/RSnip".to_owned() } else { format!("Apps/RSnip/{folder}") }
            }
            // Without the query, which may carry a key.
            Kind::Custom { url, .. } => url.split('?').next().unwrap_or_default().to_owned(),
        }
    }
}

impl Destination {
    /// A new, empty destination of `kind`, named for it, pushing by hand.
    pub fn new(kind: Kind) -> Destination {
        Destination { id: new_id(), name: kind.name().to_owned(), kind, auto: false, auto_since: None, max_width: None }
    }

    /// What's missing or wrong before it can be saved, in words for the user.
    pub fn problems(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Give it a name".into());
        }
        let required = |value: &str, what: &str| value.trim().is_empty().then(|| format!("Enter {what}"));
        let address = |value: &str, what: &str| {
            if value.trim().is_empty() {
                Some(format!("Enter {what}"))
            } else if !is_web_address(value) {
                Some(format!("{} must start with http:// or https://", capitalised(what)))
            } else {
                None
            }
        };
        // Optional, but a web address if given.
        let public = |value: &str| {
            (!value.trim().is_empty() && !is_web_address(value)).then(|| "The link to share must start with http:// or https://".to_owned())
        };
        match &self.kind {
            // No user name is fine: ~/.ssh/config or the local one is used.
            Kind::Sftp { host, port, public_url, .. } => required(host, "the server's address")
                .or_else(|| (*port == 0).then(|| "Enter a port from 1 to 65535".to_owned()))
                .or_else(|| public(public_url)),
            Kind::WebDav { url, user, public_url } => {
                address(url, "the folder's address").or_else(|| required(user, "the user name")).or_else(|| public(public_url))
            }
            // No region is fine: it's worked out from the endpoint (s3::region).
            Kind::S3 { endpoint, bucket, access_key, public_url, .. } => address(endpoint, "the endpoint")
                .or_else(|| required(bucket, "the bucket's name"))
                .or_else(|| required(access_key, "the access key"))
                .or_else(|| public(public_url)),
            Kind::Discord { .. } => None,
            Kind::Immich { server } => address(server, "the server's address"),
            Kind::Slack { channel } if channel.trim().starts_with('#') => Some("Use the channel's ID, from its details (like C0123ABCDEF), not its name".into()),
            Kind::Slack { channel } => required(channel, "the channel's ID"),
            Kind::PhotoPrism { server, .. } => address(server, "the server's address"),
            Kind::Ftps { host, port, user, public_url, .. } => required(host, "the server's address")
                .or_else(|| (*port == 0).then(|| "Enter a port from 1 to 65535".to_owned()))
                .or_else(|| required(user, "the user name"))
                .or_else(|| public(public_url)),
            Kind::Smb { share, public_url, .. } => {
                smb::parse(share, "").is_none().then(|| smb::BAD_SHARE.to_owned()).or_else(|| public(public_url))
            }
            Kind::Dropbox { app_key, .. } => required(app_key, "the app key"),
            // Signing in is the form's to check; no folder is the top of My Drive, or the app's
            // own folder in OneDrive.
            Kind::GoogleDrive { .. } | Kind::OneDrive { .. } => None,
            Kind::Custom { url, .. } => address(url, "the upload address").or_else(|| custom::problems(&uploader(&self.kind, ""))),
        }
    }
}

/// "the folder's address" as "The folder's address".
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Starts with http:// or https:// and has something after it.
fn is_web_address(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    ["http://", "https://"].iter().any(|scheme| lower.len() > scheme.len() && lower.starts_with(scheme))
}

/// A short id that's unique on this computer: the time in milliseconds and a count, in hex.
fn new_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{millis:x}-{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The saved destinations; none if there are none or the list is damaged.
pub fn load(env: &Env) -> Vec<Destination> {
    env.text_setting(options::DESTINATIONS).and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

/// Saves the list of destinations (not their secrets).
pub fn save(env: &Env, destinations: &[Destination]) {
    if let Ok(json) = serde_json::to_string(destinations) {
        env.set_text_setting(options::DESTINATIONS, &json);
    }
}

/// Keeps a secret, replacing the one there was.
type Keep = dyn Fn(&str) -> Result<(), String> + Send;
/// Keeps what a push learned about the place, with the place.
type Remember = dyn Fn(&Kind) + Send;

/// What's kept for a destination apart from its place in the list: its secret, as `push` and
/// `test` use it. A service RSnip signs in to with OAuth may give a new refresh token in place of
/// the one it was given (Microsoft does every time, and one left unused for 90 days expires), so
/// the secret can be replaced: the new one is used from then on, and kept for next time. With it
/// goes what a push learned about the place (Google Drive's folder's id), kept likewise.
pub struct Saved {
    secret: Option<String>,
    /// Keeps a new secret where the old one was (the credential store).
    keep: Box<Keep>,
    /// The destination's kind as the last push found it, if that learned anything.
    learned: Option<Kind>,
    /// Keeps that with the destination (in the list of them).
    remember: Box<Remember>,
}

impl Saved {
    pub fn new(secret: Option<String>, keep: impl Fn(&str) -> Result<(), String> + Send + 'static) -> Saved {
        Saved { secret, keep: Box::new(keep), learned: None, remember: Box::new(|_| {}) }
    }

    /// The same, with what a push learns about the place kept by `remember`.
    pub fn remembering(self, remember: impl Fn(&Kind) + Send + 'static) -> Saved {
        Saved { remember: Box::new(remember), ..self }
    }

    /// A secret that isn't kept anywhere (one typed into the form and not saved yet), so nor is
    /// what replaces it.
    pub fn unsaved(secret: Option<String>) -> Saved {
        Saved::new(secret, |_| Ok(()))
    }

    pub fn secret(&self) -> Option<&str> {
        self.secret.as_deref()
    }

    /// Uses `secret` in place of the one there was, and keeps it. If it can't be kept (the
    /// keyring went away), the push still goes, and the next one tries again: the one it replaced
    /// works for a while yet.
    pub fn replace(&mut self, secret: &str) {
        self.secret = Some(secret.to_owned());
        let _ = (self.keep)(secret);
    }

    /// Notes what a push learned about the place (`kind`, as the push found it): the next push
    /// with this uses it, and it's kept with the place.
    fn learn(&mut self, kind: Kind) {
        (self.remember)(&kind);
        self.learned = Some(kind);
    }
}

/// The list of destinations (as JSON) with what a push learned about the one with `id` (`learned`,
/// its kind as the push found it), if that changes it.
pub fn remember(json: &str, id: &str, learned: &Kind) -> Option<String> {
    let mut list: Vec<Destination> = serde_json::from_str(json).ok()?;
    let d = list.iter_mut().find(|d| d.id == id)?;
    let before = d.kind.clone();
    d.kind.learn(learned);
    (d.kind != before).then(|| serde_json::to_string(&list).ok())?
}

/// How signing in with a code shown in Settings is going (see `sign_in_with_code`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CodeEvent {
    /// The code to enter, and the page to enter it on.
    Code { user_code: String, verification_url: String },
    /// Signed in: the refresh token to save, and as whom, if the service says.
    SignedIn { refresh_token: String, name: Option<String> },
    Failed(String),
}

/// Whether this build can sign in to `kind`: it has RSnip's own app for the service.
pub fn can_sign_in(kind: &Kind) -> bool {
    match kind {
        Kind::GoogleDrive { .. } => google_drive::available(),
        Kind::OneDrive { .. } => onedrive::available(),
        _ => true,
    }
}

/// Signs in to `kind` with a code shown in Settings, saying how it's going to `report`, until the
/// user has signed in (or said no, or the code expired) or `cancelled` is set.
pub fn sign_in_with_code(kind: &Kind, cancelled: &AtomicBool, report: impl Fn(CodeEvent)) {
    let shown = |code: &oauth::DeviceCode| report(CodeEvent::Code { user_code: code.user_code.clone(), verification_url: code.verification_url.clone() });
    let signed_in = match kind {
        Kind::GoogleDrive { .. } => google_drive::sign_in(cancelled, shown),
        Kind::OneDrive { .. } => onedrive::sign_in(cancelled, shown),
        _ => Err(format!("{} isn't signed in to with a code", kind.name())),
    };
    report(match signed_in {
        Ok((refresh_token, name)) => CodeEvent::SignedIn { refresh_token, name },
        Err(e) => CodeEvent::Failed(e),
    });
}

/// Checks that `destination` can be reached with its secret (its password, key or webhook
/// address), without changing anything there, and says what it found.
pub fn test(destination: &Destination, saved: &mut Saved) -> Result<String, String> {
    let secret = saved.secret().unwrap_or_default().to_owned();
    let secret = secret.as_str();
    let result = match &destination.kind {
        Kind::Sftp { host, port, user, folder, .. } => sftp::test(&sftp::Server { host, port: *port, user, folder }),
        Kind::WebDav { url, user, .. } => webdav::test(&webdav::Folder { url, user, password: secret }),
        Kind::S3 { endpoint, region, bucket, access_key, .. } => {
            s3::test(&s3::Bucket { endpoint, region: &s3::region(endpoint, region), bucket, access_key, secret_key: secret })
        }
        Kind::Discord {} => discord::test(secret),
        Kind::Immich { server } => immich::test(server, secret),
        Kind::Slack { .. } => slack::test(secret),
        Kind::PhotoPrism { server, .. } => photoprism::test(server, secret),
        Kind::Ftps { host, port, user, folder, trusted, .. } => ftps::test(&ftps::Server { host, port: *port, user, password: secret, folder, trusted }),
        Kind::Smb { share, folder, user, .. } => smb::test(&smb::Share { share, folder, user, password: secret }),
        Kind::Dropbox { app_key, share_link, .. } => dropbox::test(app_key, saved, *share_link),
        Kind::GoogleDrive { .. } => google_drive::test(saved),
        Kind::OneDrive { .. } => onedrive::test(saved),
        Kind::Custom { .. } => custom::test(&uploader(&destination.kind, secret)),
    };
    result.map_err(|e| without(e, secret))
}

/// Sends `file` to `destination`, with its secret; the link to it there, if there is one.
pub fn push(destination: &Destination, saved: &mut Saved, file: &Path) -> Result<Option<String>, String> {
    let secret = saved.secret().unwrap_or_default().to_owned();
    let secret = secret.as_str();
    let name = file.file_name().ok_or("Not a file")?.to_string_lossy().into_owned();
    // A smaller copy goes in its place, under the same name, and is deleted afterwards.
    let shrunk = destination.max_width.map(|max| shrunk(file, max)).transpose()?.flatten();
    let file = shrunk.as_ref().map_or(file, |s| s.file.as_path());
    let result = match &destination.kind {
        Kind::Sftp { host, port, user, folder, public_url } => {
            sftp::put(&sftp::Server { host, port: *port, user, folder }, &name, file)?;
            Ok(link(public_url, &name))
        }
        Kind::WebDav { url, user, public_url } => {
            webdav::put(&webdav::Folder { url, user, password: secret }, &name, file)?;
            Ok(link(public_url, &name))
        }
        Kind::S3 { endpoint, region, bucket, prefix, access_key, public_url } => {
            let prefix = prefix.trim_matches('/');
            let key = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            s3::put(&s3::Bucket { endpoint, region: &s3::region(endpoint, region), bucket, access_key, secret_key: secret }, &key, file)?;
            Ok(link(public_url, &key))
        }
        Kind::Discord {} => discord::post(secret, file),
        Kind::Immich { server } => immich::upload(server, secret, file),
        Kind::Slack { channel } => slack::post(secret, channel, file),
        Kind::PhotoPrism { server, album } => photoprism::upload(server, secret, album, file),
        Kind::Ftps { host, port, user, folder, public_url, trusted } => {
            ftps::put(&ftps::Server { host, port: *port, user, password: secret, folder, trusted }, &name, file)?;
            Ok(link(public_url, &name))
        }
        Kind::Smb { share, folder, user, public_url } => {
            smb::put(&smb::Share { share, folder, user, password: secret }, &name, file)?;
            Ok(link(public_url, &name))
        }
        Kind::Dropbox { app_key, folder, share_link } => dropbox::upload(app_key, saved, folder, *share_link, file),
        Kind::GoogleDrive { folder, share_link, folder_id } => google_drive::upload(saved, folder, folder_id, *share_link, file),
        Kind::OneDrive { folder, share_link } => onedrive::upload(saved, folder, *share_link, file),
        Kind::Custom { .. } => custom::upload(&uploader(&destination.kind, secret), file),
    };
    result.map_err(|e| without(e, secret))
}

/// `message` with `secret` taken out of it, if it's in it: a server that echoes a key it won't
/// take mustn't put it in the push history, or on the screen.
fn without(message: String, secret: &str) -> String {
    if secret.len() >= 6 && message.contains(secret) {
        message.replace(secret, "…")
    } else {
        message
    }
}

/// A smaller copy of a screenshot, in a folder of its own that goes when it does.
struct Shrunk {
    file: std::path::PathBuf,
}

impl Drop for Shrunk {
    fn drop(&mut self) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A copy of `file` at most `max` pixels wide, in the same format and under the same name, if it's
/// a PNG or JPEG wider than that; `None` to send it as it is (narrow enough, a recording, or not
/// an image that can be read).
fn shrunk(file: &Path, max: u32) -> Result<Option<Shrunk>, String> {
    let format = match file.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("png") => image::ImageFormat::Png,
        Some("jpg" | "jpeg") => image::ImageFormat::Jpeg,
        _ => return Ok(None),
    };
    match image::image_dimensions(file) {
        Ok((width, _)) if max > 0 && width > max => {}
        _ => return Ok(None),
    }
    let failed = |e: &dyn std::fmt::Display| format!("Couldn't shrink {}: {e}", file.display());
    let img = image::ImageReader::open(file).and_then(|r| r.with_guessed_format()).map_err(|e| failed(&e))?.decode().map_err(|e| failed(&e))?;
    let img = img.resize(max, u32::MAX, image::imageops::FilterType::Lanczos3);
    let dir = std::env::temp_dir().join(format!("rsnip-shrunk-{}-{}", std::process::id(), new_id()));
    let mut builder = std::fs::DirBuilder::new();
    // Only this user can read it, as /tmp is shared on Linux.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(&dir).map_err(|e| failed(&e))?;
    let shrunk = Shrunk { file: dir.join(file.file_name().ok_or("Not a file")?) };
    let written = std::fs::File::create(&shrunk.file).map_err(|e| e.to_string()).and_then(|f| {
        let out = std::io::BufWriter::new(f);
        match format {
            image::ImageFormat::Jpeg => image::codecs::jpeg::JpegEncoder::new_with_quality(out, 90).encode_image(&img.to_rgb8()),
            _ => img.write_with_encoder(image::codecs::png::PngEncoder::new(out)),
        }
        .map_err(|e| e.to_string())
    });
    written.map_err(|e| failed(&e))?;
    Ok(Some(shrunk))
}

/// The SHA-256 fingerprint of an FTPS server's certificate, to show before it's trusted.
pub fn ftps_certificate(host: &str, port: u16) -> Result<String, String> {
    ftps::certificate(host, port)
}

/// A custom uploader's description, with `secret`.
fn uploader<'a>(kind: &'a Kind, secret: &'a str) -> custom::Uploader<'a> {
    let Kind::Custom { url, method, file_field, fields, headers, link } = kind else { unreachable!("not a custom uploader") };
    custom::Uploader { url, method, file_field, fields, headers, link, secret }
}

/// A ShareX custom uploader file (`.sxcu`) as a destination, and the token taken out of it.
pub fn import_sxcu(text: &str) -> Result<(Destination, Option<String>), String> {
    let (name, kind, secret) = custom::import(text)?;
    Ok((Destination { name, ..Destination::new(kind) }, secret))
}

/// The secret saved for `destination`, which may wait for the keyring to be unlocked; an error if
/// it needs one and has none.
pub fn saved_secret(destination: &Destination) -> Result<Option<String>, String> {
    saved_secret_from(destination, crate::secrets::get)?
}

/// As `saved_secret`, read from the credential store with `read`; the outer error is the store's,
/// the inner one that there's none saved.
pub fn saved_secret_from(destination: &Destination, read: impl FnOnce(&str) -> Result<Option<String>, String>) -> Result<Result<Option<String>, String>, String> {
    let Some(label) = destination.kind.secret_label() else { return Ok(Ok(None)) };
    Ok(match read(&destination.id)? {
        Some(secret) => Ok(Some(secret)),
        None if destination.kind.secret_optional() => Ok(None),
        None if destination.kind.sign_in().is_some() => Err(format!("Not signed in to {}; choose Edit to sign in", destination.kind.name())),
        None => Err(format!("No {} is saved; choose Edit to enter it", label.to_lowercase())),
    })
}

/// Where something pushed as `path` can be seen: under the public address given, if any.
fn link(public_url: &str, path: &str) -> Option<String> {
    let base = public_url.trim().trim_end_matches('/');
    (!base.is_empty()).then(|| format!("{base}/{}", path.split('/').map(encode).collect::<Vec<_>>().join("/")))
}

/// Percent-encodes all but the unreserved characters (RFC 3986), for a name in an address.
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::serve_each;

    fn every_kind() -> Vec<Kind> {
        Kind::ALL.iter().map(|make| make()).collect()
    }

    /// `push`, with a secret that isn't kept anywhere.
    fn push(destination: &Destination, secret: Option<&str>, file: &Path) -> Result<Option<String>, String> {
        super::push(destination, &mut Saved::unsaved(secret.map(str::to_owned)), file)
    }

    /// `test`, likewise.
    fn test(destination: &Destination, secret: Option<&str>) -> Result<String, String> {
        super::test(destination, &mut Saved::unsaved(secret.map(str::to_owned)))
    }

    #[test]
    fn a_replaced_secret_is_used_and_kept() {
        let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = kept.clone();
        let mut saved = Saved::new(Some("R-1".into()), move |new| {
            into.lock().unwrap().push(new.to_owned());
            Err("The keyring went away".into())
        });
        assert_eq!(saved.secret(), Some("R-1"));
        saved.replace("R-2");
        assert_eq!(saved.secret(), Some("R-2"), "used from now on, even when it couldn't be kept");
        assert_eq!(*kept.lock().unwrap(), ["R-2"]);
        let mut unsaved = Saved::unsaved(None);
        unsaved.replace("R-3");
        assert_eq!(unsaved.secret(), Some("R-3"));
    }

    /// A screenshot to push, with a space in its name.
    fn shot(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rsnip-push-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.png");
        std::fs::write(&file, b"png bytes").unwrap();
        file
    }

    fn to(kind: Kind) -> Destination {
        Destination::new(kind)
    }

    #[test]
    fn webdav_makes_the_folder_then_puts() {
        let reply = |status| (status, "", String::new());
        let (server, requests) = serve_each(vec![reply("409 Conflict"), reply("409 Conflict"), reply("201 Created"), reply("201 Created"), reply("201 Created")]);
        let d = to(Kind::WebDav { url: format!("{server}/dav/shots"), user: "me".into(), public_url: "https://files.example.com/shots/".into() });
        let link = push(&d, Some("pw"), &shot("webdav")).unwrap();
        assert_eq!(link.as_deref(), Some("https://files.example.com/shots/a%20b.png"));
        let requests = requests.join().unwrap();
        let sent: Vec<String> = requests.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
        assert_eq!(sent, ["PUT /dav/shots/a%20b.png", "MKCOL /dav/shots/", "MKCOL /dav/", "MKCOL /dav/shots/", "PUT /dav/shots/a%20b.png"]);
        assert_eq!(requests[0].header("Authorization"), Some("Basic bWU6cHc="));
        assert_eq!(requests[4].body, b"png bytes");
        assert_eq!(requests[4].header("Content-Type"), Some("image/png"));

        let (server, _) = serve_each(vec![reply("401 Unauthorized")]);
        let d = to(Kind::WebDav { url: server, user: "me".into(), public_url: String::new() });
        assert_eq!(test(&d, Some("wrong")), Err("The server didn't accept the user name or password".into()));
    }

    /// A real 400 × 60 PNG to push, and the bytes of it.
    fn wide_png(name: &str) -> (std::path::PathBuf, Vec<u8>) {
        let file = shot(name);
        image::RgbaImage::from_fn(400, 60, |x, _| image::Rgba([(x % 256) as u8, 90, 200, 255])).save(&file).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        (file, bytes)
    }

    fn webdav_put(max_width: Option<u32>, file: &Path) -> crate::http::tests::Received {
        let (server, requests) = serve_each(vec![("201 Created", "", String::new())]);
        let kind = Kind::WebDav { url: format!("{server}/dav"), user: "me".into(), public_url: "https://files.example.com".into() };
        let d = Destination { max_width, ..to(kind) };
        let link = push(&d, Some("pw"), file).unwrap();
        assert_eq!(link.as_deref(), Some("https://files.example.com/a%20b.png"), "under the file's own name");
        let request = requests.join().unwrap().remove(0);
        assert_eq!(request.path, "/dav/a%20b.png");
        request
    }

    #[test]
    fn a_wide_screenshot_is_shrunk_on_the_way() {
        let (file, original) = wide_png("shrink");
        let sent = webdav_put(Some(100), &file).body;
        let img = image::load_from_memory_with_format(&sent, image::ImageFormat::Png).unwrap();
        assert_eq!((img.width(), img.height()), (100, 15));
        assert_eq!(std::fs::read(&file).unwrap(), original, "the file itself is left alone");
        let leftovers = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&format!("rsnip-shrunk-{}-", std::process::id())));
        assert_eq!(leftovers.count(), 0, "the smaller copy is deleted");

        // A JPEG stays a JPEG.
        let jpeg = file.with_extension("jpg");
        image::open(&file).unwrap().to_rgb8().save(&jpeg).unwrap();
        let copy = shrunk(&jpeg, 100).unwrap().expect("shrunk");
        assert_eq!(copy.file.file_name(), jpeg.file_name());
        let bytes = std::fs::read(&copy.file).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), image::ImageFormat::Jpeg);
        assert_eq!(image::image_dimensions(&copy.file).unwrap(), (100, 15));
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn screenshots_go_as_they_are_unless_too_wide() {
        let (file, original) = wide_png("as-is");
        assert_eq!(webdav_put(None, &file).body, original, "no limit");
        assert_eq!(webdav_put(Some(400), &file).body, original, "no wider than the limit");
        assert!(shrunk(&file, 0).unwrap().is_none(), "a limit of nothing is none");
        // Recordings, and what can't be read as an image, aren't touched.
        let gif = file.with_extension("gif");
        std::fs::write(&gif, b"GIF89a").unwrap();
        assert!(shrunk(&gif, 10).unwrap().is_none());
        assert!(shrunk(&shot("not-png"), 10).unwrap().is_none(), "not really a PNG");
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_width_limit_is_kept_with_the_destination() {
        let d = Destination { max_width: Some(1280), ..to(Kind::immich()) };
        let json = serde_json::to_string(std::slice::from_ref(&d)).unwrap();
        assert!(json.contains("\"max_width\":1280"), "{json}");
        let back: Vec<Destination> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, std::slice::from_ref(&d));
        let without = serde_json::to_string(&[Destination { max_width: None, ..d }]).unwrap();
        assert!(!without.contains("max_width"), "left out when there's none, as before");
        let older: Vec<Destination> = serde_json::from_str(&without).unwrap();
        assert_eq!(older[0].max_width, None, "lists saved before it was there still load");
    }

    #[test]
    fn s3_puts_a_signed_object_under_the_prefix() {
        let (server, requests) = serve_each(vec![("200 OK", "", String::new())]);
        let bucket = Kind::S3 {
            endpoint: server.clone(),
            region: "auto".into(),
            bucket: "shots".into(),
            prefix: "/rsnip/".into(),
            access_key: "AKID".into(),
            public_url: "https://cdn.example.com".into(),
        };
        let link = push(&to(bucket.clone()), Some("secret"), &shot("s3")).unwrap();
        assert_eq!(link.as_deref(), Some("https://cdn.example.com/rsnip/a%20b.png"));
        let request = requests.join().unwrap().remove(0);
        assert_eq!((request.method.as_str(), request.path.as_str()), ("PUT", "/shots/rsnip/a%20b.png"));
        assert_eq!(request.header("x-amz-content-sha256"), Some("UNSIGNED-PAYLOAD"));
        let auth = request.header("Authorization").unwrap();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/") && auth.contains("/auto/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="), "{auth}");
        assert_eq!(request.body, b"png bytes");

        let xml = "<?xml version=\"1.0\"?>\n<Error><Code>SignatureDoesNotMatch</Code><Message>The request signature we calculated does not match</Message></Error>";
        let (server, _) = serve_each(vec![("403 Forbidden", "", xml.to_owned())]);
        let Kind::S3 { region, bucket, prefix, access_key, public_url, .. } = bucket else { unreachable!() };
        let wrong = to(Kind::S3 { endpoint: server, region, bucket, prefix, access_key, public_url });
        assert_eq!(push(&wrong, Some("wrong"), &shot("s3-wrong")), Err("The storage service replied 403: The request signature we calculated does not match".into()));
    }

    #[test]
    fn discord_posts_the_file_and_links_to_it() {
        let reply = r#"{"id":"1","attachments":[{"url":"https://cdn.discordapp.com/attachments/1/2/a_b.png"}]}"#;
        let (server, requests) = serve_each(vec![("200 OK", "Content-Type: application/json\r\n", reply.to_owned())]);
        let webhook = format!("{server}/api/webhooks/1/secret-token");
        let link = push(&to(Kind::discord()), Some(&webhook), &shot("discord")).unwrap();
        assert_eq!(link.as_deref(), Some("https://cdn.discordapp.com/attachments/1/2/a_b.png"));
        let request = requests.join().unwrap().remove(0);
        assert_eq!(request.path, "/api/webhooks/1/secret-token?wait=true");
        let body = String::from_utf8_lossy(&request.body);
        assert!(body.contains("name=\"files[0]\"; filename=\"a b.png\"") && body.contains("png bytes"), "{body}");

        let (server, _) = serve_each(vec![("404 Not Found", "", "{\"message\": \"Unknown Webhook\"}".into())]);
        let error = test(&to(Kind::discord()), Some(&format!("{server}/api/webhooks/1/secret-token"))).unwrap_err();
        assert!(error.contains("doesn't know this webhook") && !error.contains("secret-token"), "never shows the token: {error}");
        let (server, _) = serve_each(vec![("413 Payload Too Large", "", String::new())]);
        let error = push(&to(Kind::discord()), Some(&format!("{server}/api/webhooks/1/t")), &shot("discord-big")).unwrap_err();
        assert!(error.starts_with("Too big for Discord"), "{error}");
    }

    #[test]
    fn immich_uploads_an_asset_and_links_to_it() {
        let (server, requests) = serve_each(vec![("201 Created", "", r#"{"id":"7c1e","status":"created"}"#.to_owned())]);
        let link = push(&to(Kind::Immich { server: format!("{server}/") }), Some("KEY"), &shot("immich")).unwrap();
        assert_eq!(link, Some(format!("{server}/photos/7c1e")));
        let request = requests.join().unwrap().remove(0);
        assert_eq!((request.method.as_str(), request.path.as_str(), request.header("x-api-key")), ("POST", "/api/assets", Some("KEY")));
        let body = String::from_utf8_lossy(&request.body);
        for field in ["name=\"deviceId\"\r\n\r\nRSnip", "name=\"fileCreatedAt\"", "name=\"fileModifiedAt\"", "name=\"assetData\"; filename=\"a b.png\""] {
            assert!(body.contains(field), "{field} in {body}");
        }

        let (server, requests) = serve_each(vec![("200 OK", "", r#"{"email":"me@example.com","name":"Me"}"#.to_owned())]);
        assert_eq!(test(&to(Kind::Immich { server }), Some("KEY")), Ok("Connected as me@example.com".into()));
        assert_eq!(requests.join().unwrap()[0].path, "/api/users/me");
        let (server, _) = serve_each(vec![("401 Unauthorized", "", String::new())]);
        assert_eq!(test(&to(Kind::Immich { server }), Some("nope")), Err("Immich didn't accept the API key".into()));
    }

    #[test]
    fn a_secret_a_server_echoes_is_kept_out_of_what_is_said() {
        // A server that complains with the key in it, as some do.
        let (server, _) = serve_each(vec![("500 Internal Server Error", "", r#"{"message":"bad key xoxb-SECRET-123"}"#.to_owned())]);
        let said = push(&to(Kind::Immich { server }), Some("xoxb-SECRET-123"), &shot("echo")).unwrap_err();
        assert!(said.contains("bad key …") && !said.contains("SECRET"), "{said}");
        assert_eq!(without("short".into(), "ab"), "short", "a secret that short would be in anything");
    }

    #[test]
    fn custom_uploaders_come_from_sharex_files_and_push() {
        let (server, requests) = serve_each(vec![("200 OK", "", r#"{"files":[{"url":"https://z.example.com/u/a.png"}]}"#.into())]);
        let sxcu = serde_json::json!({
            "Name": "Zipline", "RequestURL": format!("{server}/api/upload"), "Headers": {"Authorization": "tok"},
            "Body": "MultipartFormData", "FileFormName": "file", "URL": "{json:files[0].url}",
        });
        let (d, secret) = import_sxcu(&sxcu.to_string()).unwrap();
        assert_eq!((d.name.as_str(), secret.as_deref(), d.problems()), ("Zipline", Some("tok"), None));
        assert_eq!(d.kind.target(), format!("{server}/api/upload"));
        assert_eq!(push(&d, secret.as_deref(), &shot("custom")), Ok(Some("https://z.example.com/u/a.png".into())));
        assert_eq!(requests.join().unwrap()[0].header("Authorization"), Some("tok"));
        assert!(d.kind.secret_optional() && !Kind::immich().secret_optional());
    }

    #[test]
    fn links_need_a_public_address() {
        assert_eq!(link("", "a.png"), None);
        assert_eq!(link(" https://x.example.com/s/ ", "dir/a #1.png").as_deref(), Some("https://x.example.com/s/dir/a%20%231.png"));
    }

    fn filled(kind: Kind) -> Destination {
        let mut d = Destination::new(kind);
        d.kind = match d.kind {
            Kind::Sftp { port, .. } => Kind::Sftp { host: "nas.local".into(), port, user: "me".into(), folder: "/shots".into(), public_url: String::new() },
            Kind::WebDav { .. } => Kind::WebDav { url: "https://dav.example.com/shots".into(), user: "me".into(), public_url: "https://x.example.com".into() },
            Kind::S3 { .. } => Kind::S3 {
                endpoint: "https://s3.example.com".into(),
                region: "auto".into(),
                bucket: "shots".into(),
                prefix: "rsnip/".into(),
                access_key: "AKIA".into(),
                public_url: String::new(),
            },
            Kind::Discord { .. } => Kind::Discord {},
            Kind::Immich { .. } => Kind::Immich { server: "https://photos.example.com".into() },
            Kind::Slack { .. } => Kind::Slack { channel: "C0123ABCDEF".into() },
            Kind::PhotoPrism { .. } => Kind::PhotoPrism { server: "https://pp.example.com".into(), album: "Screenshots".into() },
            Kind::Ftps { port, .. } => Kind::Ftps { host: "nas.local".into(), port, user: "me".into(), folder: "shots".into(), public_url: String::new(), trusted: String::new() },
            Kind::Smb { .. } => Kind::Smb { share: "\\\\nas\\shots".into(), folder: "rsnip".into(), user: String::new(), public_url: String::new() },
            Kind::Dropbox { .. } => Kind::Dropbox { app_key: "abc123".into(), folder: "/Screenshots".into(), share_link: false },
            Kind::GoogleDrive { .. } => Kind::GoogleDrive { folder: "Screenshots/RSnip".into(), share_link: true, folder_id: "1AbCfolder".into() },
            Kind::OneDrive { .. } => Kind::OneDrive { folder: "Screenshots".into(), share_link: false },
            Kind::Custom { .. } => Kind::Custom {
                url: "https://i.example.com/api/upload".into(),
                method: "POST".into(),
                file_field: "file".into(),
                fields: String::new(),
                headers: "Authorization: {secret}".into(),
                link: "{json:url}".into(),
            },
        };
        d
    }

    #[test]
    fn every_kind_survives_saving_and_loading() {
        let env = Env::sandbox(std::env::temp_dir());
        let mut all: Vec<Destination> = every_kind().into_iter().map(filled).collect();
        all[1].auto = true;
        all[1].auto_since = Some(1_700_000_000);
        save(&env, &all);
        assert_eq!(load(&env), all);
        let json = env.text_setting(options::DESTINATIONS).unwrap();
        assert!(json.contains(r#""kind":"WebDav""#) && json.contains(r#""kind":"Discord""#), "{json}");
    }

    #[test]
    fn a_missing_or_damaged_list_is_empty() {
        let env = Env::sandbox(std::env::temp_dir());
        assert!(load(&env).is_empty());
        env.set_text_setting(options::DESTINATIONS, "{not json");
        assert!(load(&env).is_empty());
        env.set_text_setting(options::DESTINATIONS, r#"[{"id":"a","name":"x","kind":"Nope","auto":false,"auto_since":null}]"#);
        assert!(load(&env).is_empty());
    }

    #[test]
    fn the_port_defaults_to_22() {
        let json = r#"{"id":"a","name":"x","kind":"Sftp","host":"h","user":"u","folder":"","auto":false,"auto_since":null}"#;
        let d: Destination = serde_json::from_str(json).unwrap();
        assert!(matches!(d.kind, Kind::Sftp { port: 22, .. }));
    }

    #[test]
    fn dropbox_makes_links_unless_told_not_to_and_needs_its_app_key() {
        let json = r#"{"id":"a","name":"x","kind":"Dropbox","app_key":"k","folder":"/S","auto":false,"auto_since":null}"#;
        let d: Destination = serde_json::from_str(json).unwrap();
        assert!(matches!(d.kind, Kind::Dropbox { share_link: true, .. }), "an older list, or one written by hand, still gets links");
        assert_eq!((d.kind.target().as_str(), d.problems()), ("/S", None));
        let new = Destination::new(Kind::dropbox());
        assert_eq!((new.kind.target().as_str(), new.problems().as_deref()), ("/Screenshots", Some("Enter the app key")));
        assert_eq!(Destination::new(Kind::Dropbox { app_key: "k".into(), folder: " ".into(), share_link: true }).kind.target(), "/");
        assert_eq!(d.kind.private_words(), ["k", "/S"]);
        let missing = saved_secret_from(&d, |_| Ok(None)).unwrap();
        assert_eq!(missing, Err("Not signed in to Dropbox; choose Edit to sign in".into()));
    }

    #[test]
    fn google_drive_makes_links_and_keeps_the_folders_id_while_its_the_same_folder() {
        let json = r#"{"id":"a","name":"x","kind":"GoogleDrive","folder":"S","auto":false,"auto_since":null}"#;
        let d: Destination = serde_json::from_str(json).unwrap();
        assert_eq!(d.kind, Kind::GoogleDrive { folder: "S".into(), share_link: true, folder_id: String::new() });
        assert!(!serde_json::to_string(&d).unwrap().contains("folder_id"), "nothing to keep till it's found");
        assert_eq!((d.kind.target().as_str(), d.problems()), ("S", None));
        assert_eq!(Kind::GoogleDrive { folder: " ".into(), share_link: true, folder_id: String::new() }.target(), "My Drive");
        assert_eq!(saved_secret_from(&d, |_| Ok(None)).unwrap(), Err("Not signed in to Google Drive; choose Edit to sign in".into()));

        let found = Kind::GoogleDrive { folder: "S ".into(), share_link: false, folder_id: "F1".into() };
        let list = serde_json::to_string(&[d.clone(), Destination::new(Kind::discord())]).unwrap();
        let remembered = remember(&list, "a", &found).expect("changed");
        let list: Vec<Destination> = serde_json::from_str(&remembered).unwrap();
        assert_eq!(list[0].kind, Kind::GoogleDrive { folder: "S".into(), share_link: true, folder_id: "F1".into() }, "only the id is taken");
        assert_eq!(remember(&remembered, "a", &found), None, "nothing new");
        assert_eq!(remember(&remembered, "gone", &found), None);
        assert_eq!(list[0].kind.private_words(), ["S", "F1"]);

        assert_eq!(Destination::new(Kind::onedrive()).kind.target(), "Apps/RSnip/Screenshots");
        let json = r#"{"id":"o","name":"x","kind":"OneDrive","folder":"/ ","auto":false,"auto_since":null}"#;
        let onedrive: Destination = serde_json::from_str(json).unwrap();
        assert_eq!((onedrive.kind.target().as_str(), onedrive.problems()), ("Apps/RSnip", None));
        assert!(matches!(onedrive.kind, Kind::OneDrive { share_link: true, .. }));
        assert_eq!(saved_secret_from(&onedrive, |_| Ok(None)).unwrap(), Err("Not signed in to OneDrive; choose Edit to sign in".into()));

        // Changed to another folder since: what was found is of the old one.
        let mut moved = Kind::GoogleDrive { folder: "Other".into(), share_link: true, folder_id: "F1".into() };
        moved.learn(&found);
        assert_eq!(moved, Kind::GoogleDrive { folder: "Other".into(), share_link: true, folder_id: String::new() });
    }

    /// Against real servers, as ci/test-destinations.sh starts them: rclone's S3 and WebDAV at
    /// `RSNIP_TEST_S3` and `RSNIP_TEST_WEBDAV`, OpenSSH's SFTP at the host `RSNIP_TEST_SFTP` and
    /// vsftpd's FTPS at `RSNIP_TEST_FTPS` and Samba's share `RSNIP_TEST_SMB`.
    /// What each keeps shows here in the folder `RSNIP_TEST_<KIND>_DIR`.
    #[test]
    #[ignore = "needs the servers ci/test-destinations.sh starts"]
    fn real_servers() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set: run ci/test-destinations.sh"));
        let png = shot("real");
        // A recording big enough that it has to stream.
        let mp4 = png.with_file_name("Recording 2026-10-24 091500.mp4");
        std::fs::write(&mp4, (0..12_000_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>()).unwrap();
        // The server has `file`, whole, in `folder`.
        let check = |folder: &Path, file: &Path| {
            let there = folder.join(file.file_name().unwrap());
            assert!(std::fs::read(&there).is_ok_and(|bytes| bytes == std::fs::read(file).unwrap()), "{} isn't the same", there.display());
        };

        let s3 = var("RSNIP_TEST_S3");
        let bucket = Kind::S3 {
            endpoint: s3.clone(),
            region: "us-east-1".into(),
            bucket: "shots".into(),
            prefix: "rsnip/today".into(),
            access_key: "rsnip".into(),
            public_url: format!("{s3}/shots"),
        };
        let d = to(bucket);
        assert_eq!(test(&d, Some("rsnip-secret")), Ok("Connected to shots".into()));
        assert!(test(&d, Some("wrong")).unwrap_err().starts_with("Access denied"));
        for file in [&png, &mp4] {
            let link = push(&d, Some("rsnip-secret"), file).unwrap();
            let name = encode(&file.file_name().unwrap().to_string_lossy());
            assert_eq!(link, Some(format!("{s3}/shots/rsnip/today/{name}")), "a link, as it has a public address");
            check(&Path::new(&var("RSNIP_TEST_S3_DIR")).join("shots/rsnip/today"), file);
        }
        println!("S3: pushed");

        let d = to(Kind::WebDav { url: format!("{}/shots/today", var("RSNIP_TEST_WEBDAV")), user: "rsnip".into(), public_url: String::new() });
        assert!(test(&d, Some("rsnip-secret")).is_ok());
        assert_eq!(test(&d, Some("wrong")), Err("The server didn't accept the user name or password".into()));
        for file in [&png, &mp4] {
            assert_eq!(push(&d, Some("rsnip-secret"), file), Ok(None), "no link without a public address");
            check(&Path::new(&var("RSNIP_TEST_WEBDAV_DIR")).join("shots/today"), file);
        }
        println!("WebDAV: pushed, making the folders");

        let d = to(Kind::Sftp { host: var("RSNIP_TEST_SFTP"), port: 22, user: "rsnip".into(), folder: "upload/shots/today".into(), public_url: String::new() });
        test(&d, None).unwrap();
        for file in [&png, &mp4] {
            assert_eq!(push(&d, None, file), Ok(None));
            check(&Path::new(&var("RSNIP_TEST_SFTP_DIR")).join("shots/today"), file);
        }
        let stranger = to(Kind::Sftp { host: var("RSNIP_TEST_SFTP"), port: 22, user: "nobody".into(), folder: String::new(), public_url: String::new() });
        assert!(test(&stranger, None).unwrap_err().contains("didn't accept your SSH keys"));
        println!("SFTP: pushed, making the folders");

        let ftps = |host: String, trusted: &str| Kind::Ftps { host, port: 21, user: "rsnip".into(), folder: "shots/today".into(), public_url: String::new(), trusted: trusted.into() };
        let d = to(ftps(var("RSNIP_TEST_FTPS"), ""));
        assert_eq!(test(&d, Some("rsnip-secret")), Ok("Connected. The folder will be made with the first push".into()));
        assert_eq!(test(&d, Some("wrong")), Err("The server didn't accept the user name or password".into()));
        for file in [&png, &mp4] {
            assert_eq!(push(&d, Some("rsnip-secret"), file), Ok(None));
            check(&Path::new(&var("RSNIP_TEST_FTPS_DIR")).join("shots/today"), file);
        }
        assert_eq!(test(&d, Some("rsnip-secret")), Ok("Connected".into()));
        // By its address the certificate (for its name) isn't trusted, until it's trusted itself.
        let ip = std::net::ToSocketAddrs::to_socket_addrs(&(var("RSNIP_TEST_FTPS"), 21)).unwrap().next().unwrap().ip().to_string();
        let untrusted = test(&to(ftps(ip.clone(), "")), Some("rsnip-secret")).unwrap_err();
        assert!(untrusted.contains("Trust the server's certificate"), "{untrusted}");
        let fingerprint = ftps_certificate(&ip, 21).unwrap();
        assert_eq!(push(&to(ftps(ip.clone(), &fingerprint)), Some("rsnip-secret"), &png), Ok(None));
        let wrong = fingerprint.replace(|c: char| c.is_ascii_hexdigit(), "0");
        assert!(test(&to(ftps(ip, &wrong)), Some("rsnip-secret")).unwrap_err().starts_with("The server's certificate has changed"));
        println!("FTPS: pushed over TLS, making the folders, and to a trusted certificate");

        let share = |user: &str| to(Kind::Smb { share: var("RSNIP_TEST_SMB"), folder: "shots/today".into(), user: user.into(), public_url: String::new() });
        let d = share("rsnip");
        assert_eq!(test(&d, Some("rsnip-secret")), Ok("Connected. The folder will be made with the first push".into()));
        assert_eq!(test(&d, Some("wrong")), Err("The server didn't accept the user name or password".into()));
        assert!(test(&share(""), None).unwrap_err().starts_with("The share didn't let RSnip in"), "no guests there");
        // Quotes and a `!` in a name are fine; a `;` would end smbclient's put and start another
        // command, so a name with one is refused rather than sent.
        let odd = png.with_file_name("Shot !ls 'a' 1.png");
        std::fs::copy(&png, &odd).unwrap();
        for file in [&png, &mp4, &odd] {
            assert_eq!(push(&d, Some("rsnip-secret"), file), Ok(None));
            check(&Path::new(&var("RSNIP_TEST_SMB_DIR")).join("shots/today"), file);
        }
        let semicolon = png.with_file_name("Shot; !ls 1.png");
        std::fs::copy(&png, &semicolon).unwrap();
        assert!(push(&d, Some("rsnip-secret"), &semicolon).unwrap_err().contains("can't be a folder or file name"));
        assert_eq!(test(&d, Some("rsnip-secret")), Ok("Connected".into()));
        println!("SMB: pushed, making the folders");
    }

    /// Against a PhotoPrism server at `RSNIP_TEST_PHOTOPRISM`, with the app password
    /// `RSNIP_TEST_PHOTOPRISM_KEY` (scopes files, sessions, albums). Run by hand against
    /// photoprism/photoprism in Docker; too big a server for CI.
    #[test]
    #[ignore = "needs a PhotoPrism server"]
    fn real_photoprism() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"));
        let d = to(Kind::PhotoPrism { server: var("RSNIP_TEST_PHOTOPRISM"), album: "RSnip test".into() });
        let key = var("RSNIP_TEST_PHOTOPRISM_KEY");
        println!("{}", test(&d, Some(&key)).unwrap());
        assert_eq!(test(&d, Some("wrong")), Err("PhotoPrism didn't accept the app password".into()));
        let png = shot("photoprism");
        // A real PNG, as PhotoPrism skips what it can't read.
        image::RgbaImage::from_pixel(64, 48, image::Rgba([200, 30, 90, 255])).save(&png).unwrap();
        assert_eq!(push(&d, Some(&key), &png), Ok(None));
    }

    #[test]
    fn every_kind_has_its_section_in_the_docs() {
        let page = include_str!("../../docs/destinations.md");
        for kind in every_kind() {
            let heading = format!("## {}", kind.name());
            assert!(page.lines().any(|l| l.trim_end() == heading), "no {heading}");
            assert!(page.contains(&format!("](#{})", kind.doc_anchor())), "{} isn't in the contents", kind.name());
        }
    }

    #[test]
    fn ids_are_unique() {
        let ids: std::collections::BTreeSet<String> = (0..1000).map(|_| new_id()).collect();
        assert_eq!(ids.len(), 1000);
    }

    #[test]
    fn kinds_say_which_secret_they_need() {
        let labels: Vec<_> = every_kind().iter().map(|k| (k.name(), k.secret_label())).collect();
        assert_eq!(
            labels,
            [
                ("SFTP", None),
                ("WebDAV", Some("Password")),
                ("S3-compatible", Some("Secret access key")),
                ("SMB share", Some("Password")),
                ("FTPS", Some("Password")),
                ("Dropbox", Some("Sign-in")),
                ("Google Drive", Some("Sign-in")),
                ("OneDrive", Some("Sign-in")),
                ("Discord", Some("Webhook URL")),
                ("Slack", Some("Bot token")),
                ("Immich", Some("API key")),
                ("PhotoPrism", Some("App password")),
                ("Custom uploader", Some("Token")),
            ]
        );
    }

    #[test]
    fn empty_ones_have_problems_and_filled_ones_do_not() {
        for kind in every_kind() {
            let d = Destination::new(kind.clone());
            // Signing in is the form's to check.
            let complete = matches!(kind, Kind::Discord { .. } | Kind::GoogleDrive { .. } | Kind::OneDrive { .. });
            assert_eq!(d.problems().is_none(), complete, "{}", kind.name());
            assert_eq!(filled(kind.clone()).problems(), None, "{}", kind.name());
        }
    }

    #[test]
    fn problems_name_what_to_fix() {
        let mut d = filled(Kind::sftp());
        d.name = "  ".into();
        assert_eq!(d.problems().as_deref(), Some("Give it a name"));
        d.name = "NAS".into();
        d.kind = Kind::Sftp { host: "".into(), port: 22, user: "me".into(), folder: "".into(), public_url: "".into() };
        assert_eq!(d.problems().as_deref(), Some("Enter the server's address"));
        d.kind = Kind::Sftp { host: "h".into(), port: 0, user: "me".into(), folder: "".into(), public_url: "".into() };
        assert_eq!(d.problems().as_deref(), Some("Enter a port from 1 to 65535"));
        d.kind = Kind::Sftp { host: "h".into(), port: 65535, user: "me".into(), folder: "".into(), public_url: "ftp://x".into() };
        assert_eq!(d.problems().as_deref(), Some("The link to share must start with http:// or https://"));

        let mut d = filled(Kind::webdav());
        d.kind = Kind::WebDav { url: "dav.example.com".into(), user: "me".into(), public_url: "".into() };
        assert_eq!(d.problems().as_deref(), Some("The folder's address must start with http:// or https://"));
        d.kind = Kind::WebDav { url: "http://".into(), user: "me".into(), public_url: "".into() };
        assert!(d.problems().is_some(), "a scheme alone isn't an address");
        d.kind = Kind::WebDav { url: "HTTP://dav.example.com".into(), user: "me".into(), public_url: "".into() };
        assert_eq!(d.problems(), None);

        let mut d = filled(Kind::immich());
        d.kind = Kind::Immich { server: "".into() };
        assert_eq!(d.problems().as_deref(), Some("Enter the server's address"));

        let mut d = filled(Kind::s3());
        d.kind = Kind::S3 { endpoint: "https://e".into(), region: "".into(), bucket: "b".into(), prefix: "".into(), access_key: "k".into(), public_url: "".into() };
        assert_eq!(d.problems(), None, "the region comes from the endpoint");
        d.kind = Kind::S3 { endpoint: "https://e".into(), region: "".into(), bucket: "".into(), prefix: "".into(), access_key: "k".into(), public_url: "".into() };
        assert_eq!(d.problems().as_deref(), Some("Enter the bucket's name"));
    }

    #[test]
    fn targets_read_well() {
        assert_eq!(filled(Kind::sftp()).kind.target(), "me@nas.local:/shots");
        assert_eq!(filled(Kind::s3()).kind.target(), "shots/rsnip on https://s3.example.com");
        assert_eq!(filled(Kind::discord()).kind.target(), "");
    }
}
