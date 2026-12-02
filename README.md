# 📦 PakScope · 包览

**原生、轻量、低功耗的 Ubuntu 软件资产管理器与安全卸载工具**

Rust + GTK4 / Libadwaita · 中文优先 · 无 Electron · 无常驻后台服务

[![Build and verify](https://github.com/lbg2002/pakscope/actions/workflows/ci.yml/badge.svg)](https://github.com/lbg2002/pakscope/actions/workflows/ci.yml)  ![Version](https://img.shields.io/badge/Version-v0.3.1-658d83)  ![License](https://img.shields.io/badge/License-MIT-888)

**[GitHub Actions 构建包](https://github.com/lbg2002/pakscope/actions)** · [交互原型（v0.1.1）](docs/UI_PREVIEW.html) · [开发计划](docs/PRODUCT_PLAN.md)

## 主要功能

| 全源软件盘点与低功耗扫描 | 安全卸载与系统维护 |
|---|---|
| APT / Snap / Flatpak / AppImage / 本地软件盘点 | 卸载前实时预览等效终端命令与选项 |
| 一键切换「桌面应用」或「预览全部包（含 CLI / 系统包 / Runtime / `/opt`）」 | APT `apt-get -s` 预演 + 核心/桌面组件自动拦截 + 二次校验 |
| 持久化增量缓存 + 元数据指纹比对（未变动来源零扫描直出） | APT `--purge` / `--auto-remove`、Snap `--purge`、Flatpak `--delete-data` |
| 单来源定点扫描 & 文件夹定点扫描 | AppImage 移入回收站及快捷方式清理、个人 `.desktop` 清理 |
| 全源「已安装文件与关联路径」可检索预览 | 专属沙盒数据独立可选回收、本地操作审计历史 |
| 虚拟化列表（流畅浏览 3,000+ 包）、JSON / CSV / TSV 导出 | GitHub Release 应用内检查更新（SHA-256 校验 + Polkit 安装） |

## 🛡️ 安全规则

- **APT**：执行 `apt-get -s` 模拟卸载，展示受影响包；遇到 `Essential` / 核心桌面保护包自动锁定按钮。确认后再次使用相同选项模拟并比对结果，再通过 Polkit 提权执行。
- **Snap**：支持标准卸载与 `--purge`（不保留恢复快照），针对 Snap Base/Runtime 组件自动启用安全锁。
- **Flatpak**：区分 `--user` 与 `--system` 安装范围，支持可选 `--delete-data`；系统级操作经 Polkit 授权，共享 Runtime 自动保护。
- **AppImage**：仅允许管理受托目录（`~/Applications`、`~/.local/bin`、`~/bin`、可选下载目录及设置中添加的自定义目录）内的普通 AppImage 文件，默认移入回收站。
- **手动/本地来源**：禁止猜测目录归属或递归删除未知目录；仅支持清理 `~/.local/share/applications` 下已验证的个人 `.desktop` 快捷方式。
- 所有命令均通过 `std::process::Command` 独立参数传递，**绝不通过 shell 拼接执行包名**。

## ⚡ 低功耗扫描策略

- `PakScope` 无常驻后台守护进程；启动与刷新默认运行增量缓存扫描（`~/.cache/pakscope/inventory_cache.json`）。
- 各来源通过轻量 `stat`（mtime / 文件大小 / 浅层目录项）生成指纹；未变化来源直接复用缓存，不派生 `dpkg-query`、`snap`、`flatpak` 等子进程。
- 支持顶栏菜单一键触发**单来源定点扫描**或**指定文件夹定点扫描**；界面列表采用 GTK4 `ListView` 虚拟化渲染与 120ms 防抖搜索，避免 3,000+ 软件包场景下的高内存/CPU 消耗。

## 安装与编译

Ubuntu 24.04 或更新版本，推荐 GNOME 桌面。需要系统 GTK4 与 Libadwaita 开发包、Rust stable。

```bash
sudo apt update
sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev libglib2.0-dev git
git clone https://github.com/lbg2002/pakscope.git
cd pakscope
cargo test --all-targets
cargo check --all-targets
cargo run --release --bin pakscope
```

CLI 低功耗盘点工具：

```bash
pakscope-scan --all --stats --json > pakscope-apps.json
pakscope-scan --source apt --stats
pakscope-scan --dir ~/Applications --stats
```

构建 DEB：

```bash
bash scripts/build-deb.sh
sudo apt install ./dist/pakscope_0.3.1_$(dpkg --print-architecture).deb
```

## 测试

`cargo test --all-targets` 覆盖识别器、多源导出、持久化增量缓存与指纹失效、定点目录扫描、全源文件路径列表、APT 模拟保护、二次校验执行、沙盒路径防逃逸、设置序列化与 SHA-256 更新校验。**真实卸载和 Polkit 交互需在桌面环境手工验证**。

MIT License · [反馈问题](https://github.com/lbg2002/pakscope/issues)
