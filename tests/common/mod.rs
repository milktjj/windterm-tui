//! 集成测试公共设施：在临时目录里起独立的 sshd、临时用户与本地 TCP 回显服务。
//!
//! * 使用临时主机密钥、临时 `authorized_keys`、临时配置；
//! * 监听 127.0.0.1 的高位随机端口；端口冲突导致 sshd 启动失败时最多重试 5 次；
//! * 临时用户名带随机后缀、密码一次性随机生成；`TestUser` Drop 时删除用户与家目录；
//! * **不修改系统 sshd 配置**，测试结束后进程与临时文件全部清理；密码不写入日志。

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tempfile::TempDir;

static USER_SEQ: AtomicU64 = AtomicU64::new(1);

/// 临时 sshd 实例。
pub struct TestSshd {
    /// 临时目录（退出时删除）。
    pub dir: TempDir,
    /// 监听端口。
    pub port: u16,
    /// 客户端私钥路径。
    pub client_key: PathBuf,
    /// 客户端公钥内容。
    pub client_pubkey: String,
    /// 登录用户名。
    pub user: String,
    child: Option<Child>,
}

impl TestSshd {
    /// 启动一个只允许公钥认证的临时 sshd。
    pub fn start_pubkey() -> std::io::Result<Self> {
        Self::start(true, None)
    }

    /// 启动一个临时 sshd。
    ///
    /// `password_auth` 为 `true` 时允许密码认证；`user` 为 `None` 时使用 root。
    /// 端口采用“选空闲端口 → 启动 sshd → 失败重试”，最多 5 次。
    pub fn start(password_auth: bool, user: Option<&str>) -> std::io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("wtui-sshd-").tempdir()?;
        let path = dir.path().to_path_buf();

        // 主机密钥与客户端密钥（ssh-keygen 默认 0600，再显式收紧一次）。
        run_ssh_keygen(&path, "hostkey")?;
        run_ssh_keygen(&path, "client_key")?;
        set_mode_0600(&path.join("hostkey"))?;
        set_mode_0600(&path.join("client_key"))?;
        let client_pubkey = std::fs::read_to_string(path.join("client_key.pub"))?;

        // authorized_keys
        std::fs::write(path.join("authorized_keys"), &client_pubkey)?;
        set_mode_0600(&path.join("authorized_keys"))?;

        let user = user.unwrap_or("root").to_string();
        let mut last_err = None;
        for attempt in 0..5u32 {
            let port = free_port()?;
            let ssdh_cfg = path.join(format!("sshd_config.{attempt}"));
            let pidfile = path.join(format!("sshd.{attempt}.pid"));
            let logfile = path.join(format!("sshd.{attempt}.log"));
            let config = format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {hostkey}\n\
                 AuthorizedKeysFile {authkeys}\n\
                 PidFile {pid}\n\
                 PasswordAuthentication {pwauth}\n\
                 PubkeyAuthentication yes\n\
                 PermitRootLogin yes\n\
                 UsePAM no\n\
                 StrictModes no\n\
                 PrintMotd no\n\
                 X11Forwarding no\n\
                 AllowTcpForwarding yes\n\
                 GatewayPorts no\n\
                 AcceptEnv *\n\
                 LogLevel ERROR\n\
                 Subsystem sftp /usr/lib/openssh/sftp-server\n",
                hostkey = path.join("hostkey").display(),
                authkeys = path.join("authorized_keys").display(),
                pid = pidfile.display(),
                pwauth = if password_auth { "yes" } else { "no" },
            );
            std::fs::write(&ssdh_cfg, config)?;
            set_mode_0600(&ssdh_cfg)?;

            let mut child = Command::new("/usr/sbin/sshd")
                .arg("-D")
                .arg("-f")
                .arg(&ssdh_cfg)
                .arg("-E")
                .arg(&logfile)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;

            match wait_ready(&mut child, port, &logfile) {
                Ok(()) => {
                    let client_key = path.join("client_key");
                    return Ok(TestSshd { dir, port, client_key, client_pubkey, user, child: Some(child) });
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| std::io::Error::other("sshd 启动失败")))
    }

    /// 主机地址。
    pub fn host(&self) -> String {
        "127.0.0.1".to_string()
    }

    /// sshd 日志（调试用；日志中不含测试密码）。
    pub fn log(&self) -> String {
        let path = self.dir.path();
        let mut out = String::new();
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("sshd.") && name.ends_with(".log") {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    out.push_str(&text);
                }
            }
        }
        out
    }
}

impl Drop for TestSshd {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // TempDir 会在 Drop 时删除整个目录。
    }
}

/// 等待 sshd 监听端口。
fn wait_ready(child: &mut Child, port: u16, logfile: &Path) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            let log = std::fs::read_to_string(logfile).unwrap_or_default();
            return Err(std::io::Error::other(format!("sshd 提前退出（{status}）：{log}")));
        }
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            // 端口可能恰好被并行测试中另一个 sshd 占用；稍等确认本进程仍存活且端口仍可连。
            std::thread::sleep(Duration::from_millis(50));
            if let Some(status) = child.try_wait()? {
                let log = std::fs::read_to_string(logfile).unwrap_or_default();
                return Err(std::io::Error::other(format!("sshd 提前退出（{status}）：{log}")));
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(std::io::Error::other("sshd 启动超时"))
}

/// 生成一个空的 ED25519 密钥。
fn run_ssh_keygen(dir: &Path, name: &str) -> std::io::Result<()> {
    let status = Command::new("/usr/bin/ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-q", "-f"])
        .arg(dir.join(name))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("ssh-keygen 失败"));
    }
    Ok(())
}

fn set_mode_0600(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// 从 `/dev/urandom` 读取随机字节（不可用时退回时间/pid 混合）。
fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let pid = std::process::id() as u128;
    let seq = USER_SEQ.fetch_add(1, Ordering::Relaxed) as u128;
    let mix = nanos ^ (pid << 32) ^ (seq << 64);
    for (i, b) in buf.iter_mut().enumerate() {
        *b = ((mix >> ((i % 16) * 8)) & 0xff) as u8 ^ (i as u8).wrapping_mul(31);
    }
    buf
}

/// 取一个空闲的高位端口。
pub fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// 一次性随机测试用户（用户名带随机后缀，密码一次性随机；Drop 时删除用户与家目录）。
pub struct TestUser {
    pub name: String,
    pub password: String,
}

impl TestUser {
    /// 创建临时系统用户（`useradd` + `chpasswd`，密码经 stdin 传递且不写日志）。
    pub fn create(prefix: &str) -> std::io::Result<Self> {
        let seq = USER_SEQ.fetch_add(1, Ordering::Relaxed);
        let rnd = random_bytes::<12>();
        let suffix = hex::encode(&rnd[0..4]);
        // 用户名只含小写字母/数字，长度可控（<= 31）。
        let prefix: String =
            prefix.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
        let prefix = &prefix[..prefix.len().min(8)];
        let name = format!("wtui{prefix}{seq}{suffix}");
        let password = hex::encode(&rnd[4..12]);
        create_user_with_password(&name, &password)?;
        Ok(Self { name, password })
    }
}

impl Drop for TestUser {
    fn drop(&mut self) {
        remove_test_user(&self.name);
    }
}

fn create_user_with_password(name: &str, password: &str) -> std::io::Result<()> {
    let _ = Command::new("/usr/sbin/userdel")
        .arg("-r")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let status = Command::new("/usr/sbin/useradd")
        .args(["-m", "-d", &format!("/tmp/{name}"), "-s", "/bin/bash"])
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("useradd 失败"));
    }
    let mut child = Command::new("/usr/sbin/chpasswd")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{name}:{password}")?;
    }
    let status = child.wait()?;
    if !status.success() {
        remove_test_user(name);
        return Err(std::io::Error::other("chpasswd 失败"));
    }
    Ok(())
}

/// 创建一个临时用户（随机后缀 + 随机密码），返回 `TestUser`（Drop 自动清理）。
pub fn create_test_user(prefix: &str) -> std::io::Result<TestUser> {
    TestUser::create(prefix)
}

/// 删除临时用户。
///
/// 先结束该用户残留的进程，再删账号，最后兜底删除家目录。
pub fn remove_test_user(name: &str) {
    // 结束残留进程，否则 userdel -r 可能失败。
    let _ = Command::new("/usr/bin/pkill")
        .args(["-u", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("/usr/sbin/userdel")
        .arg("-r")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    // userdel -r 只删除 /home 下的家目录，这里是 /tmp/<name>，兜底清理。
    let _ = std::fs::remove_dir_all(format!("/tmp/{name}"));
}

/// 把私钥转换成 OpenSSH 格式（供 `ssh-keygen -y` 验证）。
pub fn public_key_of(key: &Path) -> std::io::Result<String> {
    let out = Command::new("/usr/bin/ssh-keygen")
        .arg("-y")
        .arg("-f")
        .arg(key)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other("ssh-keygen -y 失败"));
    }
    let mut reader = BufReader::new(&out.stdout[..]);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// 绑定 127.0.0.1:0 的普通 TCP 监听器辅助。
pub fn bind_loopback_listener() -> std::io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

/// 本地回显服务（TCP echo），Exit/Drop 关闭。
pub struct EchoServer {
    pub addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl EchoServer {
    /// 启动回显服务（监听 `127.0.0.1:0`）。
    pub fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let accept_thread = std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let conn_stop = stop.clone();
                        std::thread::spawn(move || echo_connection(stream, conn_stop));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { addr, shutdown, accept_thread: Some(accept_thread) })
    }
}

fn echo_connection(mut stream: TcpStream, stop: Arc<AtomicBool>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = [0u8; 4096];
    while !stop.load(Ordering::SeqCst) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

impl Drop for EchoServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // 连接一次以唤醒非阻塞 accept 循环（如果已在循环中也会在 10ms 内退出）。
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

/// 启动本地回显服务。
pub fn start_echo_server() -> std::io::Result<EchoServer> {
    EchoServer::start()
}
