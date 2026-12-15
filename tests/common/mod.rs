//! 集成测试公共设施：在临时目录里起一个独立的 sshd。
//!
//! * 使用临时主机密钥、临时 `authorized_keys`、临时配置；
//! * 监听 127.0.0.1 的高位随机端口；
//! * **不修改系统 sshd 配置**，测试结束后进程与临时文件全部清理。

#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// 一次性的测试口令（不会出现在任何真实系统中）。
pub const TEST_PASSWORD: &str = "wtui-once-9f2b7c";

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
    pub fn start(password_auth: bool, user: Option<&str>) -> std::io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("wtui-sshd-").tempdir()?;
        let path = dir.path();

        // 主机密钥
        run_ssh_keygen(path, "hostkey")?;
        // 客户端密钥
        run_ssh_keygen(path, "client_key")?;
        let client_pubkey = std::fs::read_to_string(path.join("client_key.pub"))?;

        // authorized_keys
        std::fs::write(path.join("authorized_keys"), &client_pubkey)?;
        let _ = std::fs::set_permissions(
            path.join("authorized_keys"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        );

        let port = free_port()?;
        let user = user.unwrap_or("root").to_string();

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
             AcceptEnv *\n\
             LogLevel ERROR\n\
             Subsystem sftp /usr/lib/openssh/sftp-server\n",
            hostkey = path.join("hostkey").display(),
            authkeys = path.join("authorized_keys").display(),
            pid = path.join("sshd.pid").display(),
            pwauth = if password_auth { "yes" } else { "no" },
        );
        let cfg_path = path.join("sshd_config");
        std::fs::write(&cfg_path, config)?;
        let _ = std::fs::set_permissions(&cfg_path, std::os::unix::fs::PermissionsExt::from_mode(0o600));

        let child = Command::new("/usr/sbin/sshd")
            .arg("-D")
            .arg("-f")
            .arg(&cfg_path)
            .arg("-E")
            .arg(path.join("sshd.log"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        let client_key = path.join("client_key");
        let mut sshd = TestSshd { dir, port, client_key, client_pubkey, user, child: Some(child) };
        sshd.wait_ready()?;
        Ok(sshd)
    }

    /// 等待 sshd 监听端口。
    fn wait_ready(&mut self) -> std::io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Some(status) = self.child.as_mut().unwrap().try_wait()? {
                let log = std::fs::read_to_string(self.dir.path().join("sshd.log")).unwrap_or_default();
                return Err(std::io::Error::other(format!("sshd 提前退出（{status}）：{log}")));
            }
            if std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(std::io::Error::other("sshd 启动超时"))
    }

    /// 主机地址。
    pub fn host(&self) -> String {
        "127.0.0.1".to_string()
    }

    /// sshd 日志（调试用）。
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("sshd.log")).unwrap_or_default()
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

/// 取一个空闲的高位端口。
fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// 创建一个临时用户（用于密码认证测试），返回用户名。
pub fn create_test_user(name: &str) -> std::io::Result<()> {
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
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{name}:{TEST_PASSWORD}")?;
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(std::io::Error::other("chpasswd 失败"));
    }
    Ok(())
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
