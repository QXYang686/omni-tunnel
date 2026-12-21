use std::fmt;
use std::str::FromStr;

/// A `[bind_address:]port:host:hostport` forwarding rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub bind_address: String,
    pub bind_port: u16,
    pub host: String,
    pub host_port: u16,
}

impl FromStr for ForwardSpec {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let fields = split_fields(value)?;
        let (bind_address, bind_port, host, host_port) = match fields.as_slice() {
            [port, host, host_port] => ("127.0.0.1", *port, *host, *host_port),
            [bind_address, port, host, host_port] => (*bind_address, *port, *host, *host_port),
            _ => return Err("expected [bind_address:]port:host:hostport".to_owned()),
        };

        let bind_address = match bind_address {
            "" => "127.0.0.1",
            "*" => "0.0.0.0",
            address => address,
        };
        let bind_address = unbracket(bind_address)?;
        let host = unbracket(host)?;
        if host.is_empty() {
            return Err("host must not be empty".to_owned());
        }

        let bind_port = bind_port
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{bind_port}'"))?;
        let host_port = host_port
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{host_port}'"))?;

        Ok(Self {
            bind_address: bind_address.to_owned(),
            bind_port,
            host: host.to_owned(),
            host_port,
        })
    }
}

impl fmt::Display for ForwardSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}:{}",
            self.bind_address, self.bind_port, self.host, self.host_port
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyProtocol {
    Socks5,
    Http,
}

impl fmt::Display for ProxyProtocol {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socks5 => write!(formatter, "socks5"),
            Self::Http => write!(formatter, "http"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyForwardSpec {
    pub protocol: ProxyProtocol,
    pub bind_address: String,
    pub bind_port: u16,
}

impl ProxyForwardSpec {
    fn parse(protocol: ProxyProtocol, value: &str) -> std::result::Result<Self, String> {
        let (bind_address, bind_port) = parse_bind(value)?;
        Ok(Self {
            protocol,
            bind_address,
            bind_port,
        })
    }
}

impl fmt::Display for ProxyForwardSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}://{}:{}",
            self.protocol,
            format_address(&self.bind_address),
            self.bind_port
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebForwardSpec {
    pub bind_address: String,
    pub bind_port: u16,
}

impl WebForwardSpec {
    fn parse(value: &str) -> std::result::Result<Self, String> {
        let (bind_address, bind_port) = parse_bind(value)?;
        if bind_port == 0 {
            return Err("web forwards require a non-zero port".to_owned());
        }
        Ok(Self {
            bind_address,
            bind_port,
        })
    }
}

impl fmt::Display for WebForwardSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "web://{}:{}",
            format_address(&self.bind_address),
            self.bind_port
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardRule {
    Tcp(ForwardSpec),
    Proxy(ProxyForwardSpec),
    Web(WebForwardSpec),
}

impl FromStr for ForwardRule {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if let Some(rest) = value.strip_prefix("socks5://") {
            return Ok(Self::Proxy(ProxyForwardSpec::parse(
                ProxyProtocol::Socks5,
                rest,
            )?));
        }
        if let Some(rest) = value.strip_prefix("http://") {
            return Ok(Self::Proxy(ProxyForwardSpec::parse(
                ProxyProtocol::Http,
                rest,
            )?));
        }
        if let Some(rest) = value.strip_prefix("web://") {
            return Ok(Self::Web(WebForwardSpec::parse(rest)?));
        }
        if value.contains("://") {
            return Err("unsupported protocol; expected socks5://, http://, or web://".to_owned());
        }
        ForwardSpec::from_str(value).map(Self::Tcp)
    }
}

impl fmt::Display for ForwardRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(spec) => spec.fmt(formatter),
            Self::Proxy(spec) => spec.fmt(formatter),
            Self::Web(spec) => spec.fmt(formatter),
        }
    }
}

fn parse_bind(value: &str) -> std::result::Result<(String, u16), String> {
    let fields = split_fields(value)?;
    let (bind_address, bind_port) = match fields.as_slice() {
        [port] => ("127.0.0.1", *port),
        [bind_address, port] => (*bind_address, *port),
        _ => return Err("expected [bind_address:]port".to_owned()),
    };

    let bind_address = match bind_address {
        "" => "127.0.0.1",
        "*" => "0.0.0.0",
        address => address,
    };
    let bind_address = unbracket(bind_address)?;
    if bind_address.is_empty() {
        return Err("bind address must not be empty".to_owned());
    }
    let bind_port = bind_port
        .parse::<u16>()
        .map_err(|_| format!("invalid port '{bind_port}'"))?;

    Ok((bind_address.to_owned(), bind_port))
}

fn format_address(address: &str) -> String {
    if address.contains(':') {
        format!("[{address}]")
    } else {
        address.to_owned()
    }
}

fn split_fields(value: &str) -> std::result::Result<Vec<&str>, String> {
    let mut fields = Vec::new();
    let mut field_start = 0;
    let mut bracket_depth = 0u8;

    for (index, character) in value.char_indices() {
        match character {
            '[' => {
                bracket_depth = bracket_depth
                    .checked_add(1)
                    .filter(|depth| *depth == 1)
                    .ok_or_else(|| "invalid '[' in forwarding rule".to_owned())?;
            }
            ']' => {
                bracket_depth = bracket_depth
                    .checked_sub(1)
                    .ok_or_else(|| "unmatched ']' in forwarding rule".to_owned())?;
            }
            ':' if bracket_depth == 0 => {
                fields.push(&value[field_start..index]);
                field_start = index + 1;
            }
            _ => {}
        }
    }
    if bracket_depth != 0 {
        return Err("unclosed '[' in forwarding rule".to_owned());
    }
    fields.push(&value[field_start..]);
    Ok(fields)
}

fn unbracket(address: &str) -> std::result::Result<&str, String> {
    if let Some(inner) = address.strip_prefix('[') {
        return inner
            .strip_suffix(']')
            .ok_or_else(|| format!("unclosed '[' in address '{address}'"));
    }
    if address.contains(':') {
        return Err(format!(
            "IPv6 addresses must be enclosed in brackets: '{address}'"
        ));
    }
    Ok(address)
}

pub fn find_remote_target(
    rules: &[ForwardSpec],
    connected_address: &str,
    connected_port: u32,
) -> Option<(String, u16)> {
    if let Some(rule) = rules.iter().find(|rule| {
        u32::from(rule.bind_port) == connected_port && rule.bind_address == connected_address
    }) {
        return Some((rule.host.clone(), rule.host_port));
    }

    let mut matches = rules
        .iter()
        .filter(|rule| u32::from(rule.bind_port) == connected_port);
    let rule = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((rule.host.clone(), rule.host_port))
}

pub fn find_remote_proxy(
    rules: &[ProxyForwardSpec],
    connected_address: &str,
    connected_port: u32,
) -> Option<ProxyForwardSpec> {
    if let Some(rule) = rules.iter().find(|rule| {
        u32::from(rule.bind_port) == connected_port && rule.bind_address == connected_address
    }) {
        return Some(rule.clone());
    }

    let mut matches = rules
        .iter()
        .filter(|rule| u32::from(rule.bind_port) == connected_port);
    let rule = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(rule.clone())
}

pub fn find_remote_web(
    rules: &[WebForwardSpec],
    connected_address: &str,
    connected_port: u32,
) -> Option<WebForwardSpec> {
    if let Some(rule) = rules.iter().find(|rule| {
        u32::from(rule.bind_port) == connected_port && rule.bind_address == connected_address
    }) {
        return Some(rule.clone());
    }

    let mut matches = rules
        .iter()
        .filter(|rule| u32::from(rule.bind_port) == connected_port);
    let rule = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(rule.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpHosts {
    pub hops: Vec<JumpSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpSpec {
    pub user: Option<String>,
    pub host: String,
    pub port: u16,
}

impl FromStr for JumpHosts {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if value.is_empty() {
            return Err("jump destination must not be empty".to_owned());
        }

        let mut hops = Vec::new();
        for part in value.split(',') {
            if part.is_empty() {
                return Err("jump destination must not contain an empty hop".to_owned());
            }
            hops.push(part.parse::<JumpSpec>()?);
        }
        Ok(Self { hops })
    }
}

impl FromStr for JumpSpec {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let (user, rest) = match value.rsplit_once('@') {
            Some((user, host)) => (Some(user.to_owned()), host),
            None => (None, value),
        };
        if user.as_deref() == Some("") {
            return Err("jump user must not be empty".to_owned());
        }
        let (host, port) = parse_host_port(rest)?;
        Ok(Self { user, host, port })
    }
}

fn parse_host_port(value: &str) -> std::result::Result<(String, u16), String> {
    if value.is_empty() {
        return Err("jump host must not be empty".to_owned());
    }

    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return Err("unclosed '[' in jump destination".to_owned());
        };
        let port = if after.is_empty() {
            22
        } else if let Some(port) = after.strip_prefix(':') {
            parse_port(port)?
        } else {
            return Err("unexpected characters after ']' in jump destination".to_owned());
        };
        (host, port)
    } else if value.matches(':').count() == 1 {
        let (host, port) = value.rsplit_once(':').expect("one colon");
        (host, parse_port(port)?)
    } else {
        (value, 22)
    };

    if host.is_empty() {
        return Err("jump host must not be empty".to_owned());
    }
    Ok((host.to_owned(), port))
}

fn parse_port(value: &str) -> std::result::Result<u16, String> {
    value
        .parse::<u16>()
        .map_err(|_| format!("invalid jump port '{value}'"))
}
