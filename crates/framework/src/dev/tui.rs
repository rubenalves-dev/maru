use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    future::Future,
    io::{self, IsTerminal, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Attribute, Color, Print, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use tokio::{net::TcpStream, sync::Notify, time::MissedTickBehavior};

const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub label: String,
    pub url: String,
    pub address: SocketAddr,
}

impl Endpoint {
    pub fn new(label: impl Into<String>, address: SocketAddr, path: &str) -> Self {
        let address = connect_addr(address);
        Self {
            label: label.into(),
            url: format_url(address, path),
            address,
        }
    }
}

fn connect_addr(address: SocketAddr) -> SocketAddr {
    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), address.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), address.port())
        }
        _ => address,
    }
}

fn format_url(address: SocketAddr, path: &str) -> String {
    let host = match address.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        format!("http://{host}:{}/", address.port())
    } else {
        format!("http://{host}:{}/{path}", address.port())
    }
}

#[derive(Debug, Clone)]
pub struct DevTui {
    title: String,
    endpoints: Vec<Endpoint>,
    refresh: Duration,
}

impl DevTui {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            endpoints: Vec::new(),
            refresh: Duration::from_secs(1),
        }
    }

    pub fn endpoint(mut self, label: impl Into<String>, address: SocketAddr, path: &str) -> Self {
        self.endpoints.push(Endpoint::new(label, address, path));
        self
    }

    pub fn add_endpoints<I>(mut self, endpoints: I) -> Self
    where
        I: IntoIterator<Item = Endpoint>,
    {
        self.endpoints.extend(endpoints);
        self
    }

    pub fn refresh(mut self, interval: Duration) -> Self {
        self.refresh = interval;
        self
    }

    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints
    }

    pub fn render(&self, statuses: &[bool]) -> String {
        let label_width = self
            .endpoints
            .iter()
            .map(|endpoint| endpoint.label.chars().count())
            .max()
            .unwrap_or(0)
            .max(6);
        let mut out = format!("{}\n  development endpoints\n\n", self.title);
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let status = if statuses.get(index).copied().unwrap_or(false) {
                "OPEN"
            } else {
                "CLOSED"
            };
            let _ = writeln!(
                out,
                "  {status:<6}  {:<label_width$}  {}",
                endpoint.label, endpoint.url
            );
        }
        let _ = write!(out, "\n  ports: {}", self.port_summary(statuses));
        out
    }

    pub fn print_plain(&self) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{}", self.title);
        for endpoint in &self.endpoints {
            let _ = writeln!(out, "  {:<8} {}", endpoint.label, endpoint.url);
        }
        let _ = out.flush();
    }

    fn port_summary(&self, statuses: &[bool]) -> String {
        let mut ports: BTreeMap<u16, bool> = BTreeMap::new();
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let open = statuses.get(index).copied().unwrap_or(false);
            *ports.entry(endpoint.address.port()).or_insert(false) |= open;
        }
        ports
            .into_iter()
            .map(|(port, open)| {
                let state = if open { "open" } else { "closed" };
                format!("{port} ({state})")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    async fn probe_all(&self) -> Vec<bool> {
        let addresses: BTreeSet<SocketAddr> = self
            .endpoints
            .iter()
            .map(|endpoint| endpoint.address)
            .collect();
        let mut results: BTreeMap<SocketAddr, bool> = BTreeMap::new();
        for address in addresses {
            let open = matches!(
                tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(address)).await,
                Ok(Ok(_))
            );
            results.insert(address, open);
        }
        self.endpoints
            .iter()
            .map(|endpoint| results[&endpoint.address])
            .collect()
    }

    pub async fn run(self) -> io::Result<()> {
        if !io::stdout().is_terminal() {
            self.print_plain();
            let _ = tokio::signal::ctrl_c().await;
            return Ok(());
        }
        let _guard = TerminalGuard::enter()?;
        let mut out = io::stdout();
        let mut statuses = self.probe_all().await;
        let mut last_probe = Instant::now();
        self.draw(&mut out, &statuses)?;

        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ctrl_c = Box::pin(tokio::signal::ctrl_c());
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let due = last_probe.elapsed() >= self.refresh;
                    if due {
                        statuses = self.probe_all().await;
                        last_probe = Instant::now();
                    }
                    let mut dirty = due;
                    while event::poll(Duration::ZERO)? {
                        match event::read()? {
                            Event::Key(key)
                                if key.kind == KeyEventKind::Press
                                    && is_quit_key(key.code, key.modifiers) =>
                            {
                                return Ok(());
                            }
                            Event::Resize(_, _) => dirty = true,
                            _ => {}
                        }
                    }
                    if dirty {
                        self.draw(&mut out, &statuses)?;
                    }
                }
                _ = &mut ctrl_c => return Ok(()),
            }
        }
    }

    pub(crate) async fn drive<S>(self, server: S) -> io::Result<()>
    where
        S: Future<Output = io::Result<()>>,
    {
        if !io::stdout().is_terminal() {
            self.print_plain();
            return server.await;
        }
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => result,
            result = self.run() => result,
        }
    }

    pub(crate) async fn drive_with_quit<S>(self, server: S, quit: Arc<Notify>) -> io::Result<()>
    where
        S: Future<Output = io::Result<()>>,
    {
        if !io::stdout().is_terminal() {
            self.print_plain();
            return server.await;
        }
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => result,
            result = self.run() => {
                quit.notify_one();
                match result {
                    Ok(()) => server.await,
                    Err(error) => Err(error),
                }
            }
        }
    }

    fn draw(&self, out: &mut impl Write, statuses: &[bool]) -> io::Result<()> {
        let label_width = self
            .endpoints
            .iter()
            .map(|endpoint| endpoint.label.chars().count())
            .max()
            .unwrap_or(0)
            .max(6);
        execute!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
        queue!(
            out,
            SetAttribute(Attribute::Bold),
            Print(&self.title),
            SetAttribute(Attribute::Reset),
            Print("\r\n  development endpoints\r\n\r\n")
        )?;
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let open = statuses.get(index).copied().unwrap_or(false);
            let (color, status) = if open {
                (Color::Green, "OPEN")
            } else {
                (Color::Red, "CLOSED")
            };
            queue!(
                out,
                Print("  "),
                SetForegroundColor(color),
                Print(format!("{status:<6}")),
                SetForegroundColor(Color::Reset),
                Print(format!(
                    "  {:<label_width$}  {}\r\n",
                    endpoint.label, endpoint.url
                ))
            )?;
        }
        queue!(
            out,
            Print(format!("\r\n  ports: {}", self.port_summary(statuses))),
            Print("\r\n\r\n  q / Esc / Ctrl-C to quit\r\n")
        )?;
        out.flush()
    }
}

fn is_quit_key(code: KeyCode, modifiers: KeyModifiers) -> bool {
    match code {
        KeyCode::Char('q') | KeyCode::Esc => true,
        KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => true,
        _ => false,
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        if let Err(error) = execute!(io::stdout(), EnterAlternateScreen, cursor::Hide) {
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_usable_loopback_url_for_unspecified_bind() {
        let endpoint = Endpoint::new("API", "0.0.0.0:8080".parse().unwrap(), "/");
        assert_eq!(endpoint.url, "http://127.0.0.1:8080/");
        let docs = Endpoint::new("Docs", "[::]:8080".parse().unwrap(), "/docs");
        assert_eq!(docs.url, "http://[::1]:8080/docs");
    }

    #[test]
    fn render_lists_endpoints_statuses_and_ports() {
        let tui = DevTui::new("Helpdesk")
            .endpoint("API", "127.0.0.1:8080".parse().unwrap(), "/")
            .endpoint("Docs", "127.0.0.1:8080".parse().unwrap(), "/docs");
        let rendered = tui.render(&[true, true]);
        assert!(rendered.contains("Helpdesk"));
        assert!(rendered.contains("OPEN    API"));
        assert!(rendered.contains("http://127.0.0.1:8080/docs"));
        assert!(rendered.contains("8080 (open)"));
    }

    #[tokio::test]
    async fn probe_reports_listening_and_closed_ports() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let closed = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            addr
        };
        let tui = DevTui::new("Test")
            .endpoint("Open", addr, "/")
            .endpoint("Closed", closed, "/");
        assert_eq!(tui.probe_all().await, vec![true, false]);
    }
}
