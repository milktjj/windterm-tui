#!/usr/bin/env python3
"""真实二进制 PTY 冒烟测试。

流程：
 1. 在临时目录起一个独立的 sshd（临时主机密钥 / 临时 authorized_keys / 高位端口）；
 2. 生成一份指向该 sshd 的 windterm-tui 配置；
 3. 用 PTY 启动 `wtui`（真实二进制），抓取屏幕输出；
 4. 命令模式按 b 开关侧栏；l 把焦点切到侧栏、a 新建主机并保存（写入 config.toml）；
 5. g（选到第一台主机）→ Enter（连接并进入终端模式）；
 6. 终端模式按 Esc 回到命令模式、再按 i 进入终端模式，执行 `echo PTY_SMOKE_OK`；
 7. 检查会话栏已显示 `[1] smokehost`，命令模式按 w 弹出关闭会话确认后 Esc 取消；
 8. 打开 SFTP 面板、切到 SFTP 焦点按 u 打开本地浏览器，再关闭恢复；
 9. Esc 回到命令模式后按 q 退出；清理：结束进程、杀掉 sshd、删除临时目录。

用法： python3 scripts/pty_smoke.py [--binary target/debug/wtui]
退出码 0 表示通过。
"""

import argparse
import atexit
import errno
import os
import pty
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

SSH_KEYGEN = "/usr/bin/ssh-keygen"
SSHD = "/usr/sbin/sshd"

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][A-Z0-9]|\x1b[=>]|\r")


def log(msg):
    print(f"[pty-smoke] {msg}", flush=True)


def stop_pty_process(pid, fd=None, graceful=0.0, kill_group=False):
    """终止并 waitpid 回收一个 PTY 子进程，确保内核已释放其文件描述符与 flock。"""
    if pid is None:
        return
    reaped = False
    if graceful > 0:
        deadline = time.time() + graceful
        while time.time() < deadline:
            try:
                wpid, _ = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                reaped = True
                break
            except InterruptedError:
                continue
            if wpid == pid:
                reaped = True
                break
            time.sleep(0.02)
    if not reaped:
        try:
            if kill_group:
                os.killpg(os.getpgid(pid), signal.SIGKILL)
            else:
                os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        except OSError:
            pass
        # SIGKILL 是异步的；必须 waitpid 回收后再允许启动下一实例。
        while True:
            try:
                wpid, _ = os.waitpid(pid, 0)
                if wpid == pid:
                    break
            except InterruptedError:
                continue
            except ChildProcessError:
                break
    if fd is not None:
        try:
            os.close(fd)
        except OSError:
            pass


def wait_for_config_lock_free(root, timeout=3.0):
    """确认 config_root/.lock 未被旧实例持有（避免 SIGKILL 后启动竞态）。"""
    lock_path = os.path.join(root, ".lock")
    if not os.path.exists(lock_path):
        return True
    import fcntl

    deadline = time.time() + timeout
    while True:
        fd = None
        try:
            fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as e:
                if e.errno not in (errno.EACCES, errno.EAGAIN):
                    raise
                if time.time() >= deadline:
                    return False
            else:
                fcntl.flock(fd, fcntl.LOCK_UN)
                return True
        finally:
            if fd is not None:
                os.close(fd)
        time.sleep(0.02)


def free_port():
    import socket

    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def strip_ansi(data: bytes) -> str:
    return ANSI_RE.sub("", data.decode("utf-8", "replace"))


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, **kw)



def vault_phase(binary, tmp):
    """阶段 A：凭据库的创建与解锁（真实二进制 + PTY，隔离 HOME/XDG_CONFIG_HOME）。"""
    vault_file = os.path.join(tmp, "vault.bin")
    app_cfg = os.path.join(tmp, "config.toml")
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    env["HOME"] = tmp
    env["XDG_CONFIG_HOME"] = os.path.join(tmp, "xdg")

    def spawn():
        pid, fd = pty.fork()
        if pid == 0:
            os.environ.update(env)
            os.execv(binary, [binary, "--config", app_cfg, "--vault", vault_file])
            os._exit(127)
        return pid, fd

    def pump(fd, sec, out):
        end = time.time() + sec
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.2)
            if fd in r:
                try:
                    d = os.read(fd, 65536)
                except OSError:
                    return
                if not d:
                    return
                out.extend(d)

    current = None
    try:
        # 第一次：创建凭据库
        pid, fd = spawn()
        current = (pid, fd)
        out = bytearray()
        pump(fd, 1.5, out)
        if "主密码" not in strip_ansi(bytes(out)):
            log("失败：没有出现主密码提示")
            return False
        os.write(fd, b"smoke-master-pass\r")
        pump(fd, 2.0, out)
        if not os.path.exists(vault_file):
            log("失败：凭据库文件没有被创建")
            return False
        mode = os.stat(vault_file).st_mode & 0o777
        if mode != 0o600:
            log(f"失败：凭据库权限应为 0600，实际 {oct(mode)}")
            return False
        with open(vault_file, "rb") as f:
            if b"smoke-master-pass" in f.read():
                log("失败：凭据库文件里出现了明文主密码")
                return False
        log("PASS-0a 凭据库已创建（0600，文件内无明文主密码）")
        time.sleep(0.2)
        os.write(fd, b"q")
        pump(fd, 0.8, out)
        stop_pty_process(pid, fd, graceful=0.5)
        current = None
        if not wait_for_config_lock_free(tmp):
            log("失败：凭据库实例退出后配置目录写锁仍未释放")
            return False

        # 第二次：错误主密码应被拒绝
        pid, fd = spawn()
        current = (pid, fd)
        out = bytearray()
        pump(fd, 1.5, out)
        if "主密码" not in strip_ansi(bytes(out)):
            log("失败：解锁时没有出现主密码提示")
            return False
        os.write(fd, b"wrong-master\r")
        pump(fd, 1.5, out)
        if "主密码错误" not in strip_ansi(bytes(out)):
            log("失败：错误主密码没有给出明确提示")
            return False
        log("PASS-0b 错误主密码被明确拒绝")
        os.write(fd, b"smoke-master-pass\r")
        pump(fd, 1.5, out)
        time.sleep(0.2)
        os.write(fd, b"q")
        pump(fd, 0.8, out)
        stop_pty_process(pid, fd, graceful=0.5)
        current = None
        if not wait_for_config_lock_free(tmp):
            log("失败：解锁实例退出后配置目录写锁仍未释放")
            return False
        return True
    finally:
        if current is not None:
            stop_pty_process(current[0], current[1])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default="target/debug/wtui")
    ap.add_argument("--timeout", type=float, default=45.0)
    args = ap.parse_args()

    repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    binary = args.binary
    if not os.path.isabs(binary):
        binary = os.path.join(repo, binary)
    if not os.path.exists(binary):
        log(f"找不到二进制 {binary}，请先 cargo build")
        return 2

    tmp = tempfile.mkdtemp(prefix="wtui-pty-")
    sshd_proc = None
    child = None

    def cleanup():
        nonlocal child
        if child is not None:
            pid = child
            child = None
            stop_pty_process(pid, kill_group=True)
            wait_for_config_lock_free(tmp, timeout=1.0)
        if sshd_proc is not None and sshd_proc.poll() is None:
            try:
                sshd_proc.terminate()
                sshd_proc.wait(timeout=5)
            except Exception:
                try:
                    sshd_proc.kill()
                    sshd_proc.wait(timeout=2)
                except Exception:
                    pass
        elif sshd_proc is not None:
            try:
                sshd_proc.wait(timeout=1)
            except Exception:
                pass
        shutil.rmtree(tmp, ignore_errors=True)

    atexit.register(cleanup)

    # ---- 1. 临时 sshd ----
    hostkey = os.path.join(tmp, "hostkey")
    clientkey = os.path.join(tmp, "client_key")
    run([SSH_KEYGEN, "-t", "ed25519", "-N", "", "-q", "-f", hostkey])
    run([SSH_KEYGEN, "-t", "ed25519", "-N", "", "-q", "-f", clientkey])
    shutil.copyfile(clientkey + ".pub", os.path.join(tmp, "authorized_keys"))
    os.chmod(os.path.join(tmp, "authorized_keys"), 0o600)

    port = free_port()
    cfg = os.path.join(tmp, "sshd_config")
    with open(cfg, "w") as f:
        f.write(
            f"Port {port}\n"
            "ListenAddress 127.0.0.1\n"
            f"HostKey {hostkey}\n"
            f"AuthorizedKeysFile {os.path.join(tmp, 'authorized_keys')}\n"
            f"PidFile {os.path.join(tmp, 'sshd.pid')}\n"
            "PasswordAuthentication no\n"
            "PubkeyAuthentication yes\n"
            "PermitRootLogin yes\n"
            "UsePAM no\n"
            "StrictModes no\n"
            "PrintMotd no\n"
            "AllowTcpForwarding yes\n"
            "LogLevel ERROR\n"
            "Subsystem sftp /usr/lib/openssh/sftp-server\n"
        )
    os.chmod(cfg, 0o600)
    sshd_proc = subprocess.Popen(
        [SSHD, "-D", "-f", cfg, "-E", os.path.join(tmp, "sshd.log")],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )

    import socket

    deadline = time.time() + 15
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                break
        except OSError:
            if sshd_proc.poll() is not None:
                log("sshd 启动失败")
                return 2
            time.sleep(0.05)
    else:
        log("sshd 启动超时")
        return 2
    log(f"临时 sshd 已启动：127.0.0.1:{port}")

    # ---- 2. windterm-tui 配置 ----
    app_cfg = os.path.join(tmp, "config.toml")
    with open(app_cfg, "w") as f:
        f.write(
            "[general]\n"
            "sidebar_visible = true\n"
            "sidebar_width = 34\n"
            "\n"
            "[[hosts]]\n"
            'id = "smoke-host"\n'
            'name = "smokehost"\n'
            'host = "127.0.0.1"\n'
            f"port = {port}\n"
            'username = "root"\n'
            'auth = "key"\n'
            f'private_key_path = "{clientkey}"\n'
        )

    # 单实例锁要求同一 config_root 同时只能有一个 GUI 进程，因此先跑凭据库阶段，
    # 再启动持有长期写锁的主 TUI 进程。
    if not vault_phase(binary, tmp) or not wait_for_config_lock_free(tmp):
        return 1

    # ---- 3. PTY 启动 ----
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    env["COLUMNS"] = "120"
    env["LINES"] = "40"
    # 隔离真实用户目录：配置/凭据/根目录都指向临时目录。
    env["HOME"] = tmp
    env["XDG_CONFIG_HOME"] = os.path.join(tmp, "xdg")
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(repo)
        os.environ.update(env)
        os.execv(binary, [binary, "--no-vault", "--config", app_cfg])
        os._exit(127)

    child = pid
    try:
        import fcntl
        import struct
        import termios

        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    except Exception:
        pass

    captured = bytearray()

    def pump(seconds):
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.2)
            if fd in r:
                try:
                    data = os.read(fd, 65536)
                except OSError as e:
                    if e.errno in (errno.EIO,):
                        return
                    raise
                if not data:
                    return
                captured.extend(data)

    def wait_for(text, timeout, start=0):
        end = time.time() + timeout
        while time.time() < end:
            pump(0.2)
            if text in strip_ansi(bytes(captured[start:])):
                return True
        return False

    try:
        pump(2.0)
        screen = strip_ansi(bytes(captured))
        if "smokehost" not in screen:
            log("失败：屏幕上没有出现主机名 smokehost")
            log(repr(screen[-2000:]))
            return 1
        log("PASS-1 主机列表已渲染（能看到 smokehost）")

        # 鼠标菜单：点击顶部菜单条「帮助」（第 1 行，第 20 列）展开下拉，
        # 再点击第一项「帮助/按键说明」（下拉第一行）打开帮助弹窗。
        # SGR 鼠标序列使用 1-based 列/行；0 表示左键按下。
        def sgr_click(col0, row0):
            return f"\x1b[<0;{col0 + 1};{row0 + 1}M\x1b[<0;{col0 + 1};{row0 + 1}m".encode()

        os.write(fd, sgr_click(19, 0))
        pump(0.5)
        os.write(fd, sgr_click(20, 2))
        if not wait_for("全局快捷键", 5):
            log("失败：点击菜单条「帮助」→「帮助/按键说明」没有打开帮助弹窗")
            log(repr(strip_ansi(bytes(captured))[-2000:]))
            return 1
        log("PASS-1b 顶部菜单条鼠标点击展开下拉并触发帮助弹窗")
        os.write(fd, b"\x1b")
        pump(0.5)

        # 命令模式全局单键 b：隐藏再显示侧栏（不再需要 leader）。
        os.write(fd, b"b")
        time.sleep(0.3)
        os.write(fd, b"b")
        time.sleep(0.3)

        # ---- 新建主机并保存（默认启动在命令模式） ----
        # l 把焦点切到侧栏 → a 打开新建主机弹窗。
        mark = len(captured)
        os.write(fd, b"l")
        time.sleep(0.2)
        os.write(fd, b"a")
        if not wait_for("新建主机", 5, mark):
            log("失败：l → a 没有打开新建主机弹窗")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        time.sleep(0.2)
        # 初始在名称字段编辑中：输入名称 → Enter 结束编辑。
        os.write(fd, b"smoke2\r")
        time.sleep(0.2)
        # Tab 到主机字段 → Enter 编辑 → 输入地址 → Enter 结束编辑。
        os.write(fd, b"\t\r10.1.2.3\r")
        time.sleep(0.2)
        # Tab 到端口字段 → Enter 编辑 → 清空 22 → 输入 2200。
        os.write(fd, b"\t\r\x7f\x7f2200")
        time.sleep(0.2)
        # 正在编辑端口时直接 Ctrl+S（0x13）：应保存且不能把 's' 写进端口。
        mark = len(captured)
        os.write(fd, b"\x13")
        if not wait_for("主机已保存", 5, mark):
            log("失败：Ctrl+S 没有保存新建主机")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        pump(0.5)
        with open(app_cfg, "r", encoding="utf-8") as f:
            saved_cfg = f.read()
        if (
            'name = "smoke2"' not in saved_cfg
            or 'host = "10.1.2.3"' not in saved_cfg
            or "port = 2200" not in saved_cfg
        ):
            log("失败：新建主机没有正确写入 config.toml")
            log(saved_cfg)
            return 1
        log("PASS-1c 新建主机已通过 Ctrl+S 保存并写入 config.toml（端口 2200）")

        # 焦点仍在侧栏：g 选到第一台主机（smokehost），Enter 连接并进入终端模式。
        os.write(fd, b"g")
        time.sleep(0.3)

        # Enter：连接并进入终端模式
        os.write(fd, b"\r")
        if not wait_for("已连接到", 15):
            log("失败：侧栏 Enter 没有连接到 smokehost")
            log(repr(strip_ansi(bytes(captured))[-3000:]))
            return 1
        pump(0.5)
        log("PASS-2 已通过命令模式侧栏 Enter 连接（进入终端模式）")
        if not wait_for("[1] smokehost", 5):
            log("失败：会话栏没有显示活动会话 chip [1] smokehost")
            log(repr(strip_ansi(bytes(captured))[-2500:]))
            return 1
        log("PASS-2d 会话栏已渲染活动会话 chip（[1] smokehost）")

        # 终端模式 Esc：退回命令模式（不发给远端）。
        mark = len(captured)
        os.write(fd, b"\x1b")
        if not wait_for("命令", 5, mark):
            log("失败：终端模式 Esc 没有退回命令模式")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        log("PASS-2b 终端模式 Esc 退回命令模式")
        # 命令模式 i：进入终端模式。
        mark = len(captured)
        os.write(fd, b"i")
        if not wait_for("终端", 5, mark):
            log("失败：命令模式 i 没有进入终端模式")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        log("PASS-2c 命令模式 i 进入终端模式")

        # 在会话里执行命令（终端模式下直接输入）
        os.write(fd, b"echo PTY_SMOKE_OK\r")
        ok = wait_for("PTY_SMOKE_OK", 20)
        pump(1.0)
        screen = strip_ansi(bytes(captured))
        if not ok:
            log("失败：屏幕上没有出现 PTY_SMOKE_OK")
            log(repr(screen[-3000:]))
            return 1
        log("PASS-3 远端输出已渲染到屏幕（PTY_SMOKE_OK）")

        # 退出：Esc 回命令模式 → w 弹出关闭会话确认（Esc 取消）→ q → y 确认退出。
        os.write(fd, b"\x1b")
        time.sleep(0.2)

        # R5：SFTP 面板 + 本地浏览器基本流程（真实二进制）。
        mark = len(captured)
        os.write(fd, b"s")
        time.sleep(0.4)
        os.write(fd, b"l")
        time.sleep(0.2)
        os.write(fd, b"l")
        if not wait_for("▶ SFTP", 6, mark):
            log("失败：打开 SFTP 面板并切换焦点失败")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2500:]))
            return 1
        log("PASS-3c SFTP 面板已打开并切到 SFTP 焦点")
        mark = len(captured)
        os.write(fd, b"u")
        if not wait_for("选择本地文件", 6, mark):
            log("失败：SFTP 焦点按 u 没有打开本地浏览器")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2500:]))
            return 1
        pump(0.4)
        modal_screen = strip_ansi(bytes(captured[mark:]))
        if "选择本地文件" not in modal_screen or "路径:" not in modal_screen or "隐藏文件" not in modal_screen:
            log("失败：本地浏览器界面内容不完整")
            log(repr(modal_screen[-2500:]))
            return 1
        log("PASS-3d 本地浏览器已打开（路径栏 / 隐藏文件开关 / 按钮可见）")
        # Esc 关闭本地浏览器，再按 s 隐藏 SFTP 面板（焦点收回终端）。
        os.write(fd, b"\x1b")
        time.sleep(0.3)
        os.write(fd, b"s")
        time.sleep(0.3)

        mark = len(captured)
        os.write(fd, b"w")
        if not wait_for("确定要关闭会话", 5, mark):
            log("失败：活动会话按 w 没有出现关闭会话确认框")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        os.write(fd, b"\x1b")
        time.sleep(0.3)
        log("PASS-3b 活动会话按 w 弹出关闭确认框，Esc 取消")
        mark = len(captured)
        os.write(fd, b"q")
        if not wait_for("确定退出", 5, mark):
            log("失败：有活动会话时按 q 没有出现退出确认框")
            log(repr(strip_ansi(bytes(captured[mark:]))[-2000:]))
            return 1
        os.write(fd, b"y")
        time.sleep(0.5)
        log("PASS-4 有活动会话时 q 弹出确认框，y 确认退出")
        log("全部通过")
        return 0
    finally:
        cleanup()


if __name__ == "__main__":
    sys.exit(main())
