"""单文件启动器外壳：把运行时文件打进 exe，首次运行解包到本地目录再拉起启动器。

打包命令见 build-single.ps1：payload.zip 通过 --add-data 作为资源嵌入。
"""

import ctypes
import hashlib
import os
import shutil
import subprocess
import sys
import zipfile

APP_NAME = "AolaLauncher"
VERSION = "0.1.0"
LAUNCHER = "xingqi-launcher.exe"


def base_dir():
    # PyInstaller 解包目录（--onefile 运行时为 _MEIPASS）
    return getattr(sys, "_MEIPASS", os.path.dirname(os.path.abspath(__file__)))


def payload_path():
    return os.path.join(base_dir(), "payload.zip")


def payload_tag(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return "%s-%s" % (VERSION, digest.hexdigest()[:12])


def runtime_dir(tag):
    root = os.environ.get("LOCALAPPDATA") or os.path.expanduser("~")
    return os.path.join(root, APP_NAME, "runtime", tag)


def extract(payload, target):
    temp = target + ".tmp-%d" % os.getpid()
    shutil.rmtree(temp, ignore_errors=True)
    os.makedirs(temp)
    with zipfile.ZipFile(payload) as archive:
        archive.extractall(temp)
    os.makedirs(os.path.dirname(target), exist_ok=True)
    try:
        os.rename(temp, target)
    except OSError:
        # 另一个实例已经解包完成
        shutil.rmtree(temp, ignore_errors=True)
    return os.path.join(target, LAUNCHER)


def fail(message):
    ctypes.windll.user32.MessageBoxW(None, message, APP_NAME, 0x10)
    return 1


def main():
    payload = payload_path()
    if not os.path.isfile(payload):
        return fail("缺少运行时资源：payload.zip")

    target = runtime_dir(payload_tag(payload))
    launcher = os.path.join(target, LAUNCHER)
    if not os.path.isfile(launcher):
        try:
            launcher = extract(payload, target)
        except Exception as error:  # noqa: BLE001
            return fail("解包运行时文件失败：%s" % error)

    if "--extract-only" in sys.argv[1:]:
        # 窗口模式下没有 stdout，测试时仅在控制台存在时输出
        if sys.stdout is not None:
            print(target)
        return 0

    try:
        process = subprocess.Popen([launcher] + sys.argv[1:], cwd=target)
    except Exception as error:  # noqa: BLE001
        return fail("启动失败：%s" % error)
    return process.wait()


if __name__ == "__main__":
    sys.exit(main())
