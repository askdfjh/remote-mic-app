# 小米蓝牙遥控器 Linux 无线麦（xiaomi-remote-mic）

把小米蓝牙遥控器 2（RC001）/ 2 Pro（RC003）变成 Linux 上的无线语音麦克风。
按住语音键说话，系统里出现一个可选的虚拟麦克风设备，任何输入法/AI 客户端都能直接用它收音。

本目录是 [HD838A/remote-mic-app](https://github.com/HD838A/remote-mic-app)（无线麦 SayAll）的
Linux 移植分支，遵循 GPL-3.0-only。ATVV 协议参数提取自上游 `ATVVProtocol.swift` 与
`XiaomiBluetoothBridge.swift`。

## 原理

```
遥控器 (BLE) ──ATVV Audio 通知──> BlueZ ──> 本程序
                                            ├─ IMA/DVI ADPCM 解码 (16kHz/单声道)
                                            ├─ 三点平滑 + 限幅
                                            └─> PulseAudio/PipeWire 虚拟 sink
                                                  └─> 应用选择「Monitor of Xiaomi-Remote-Mic」当麦克风
遥控器语音键 (HID F5) ──> evdev 监听 ──> 开麦/关麦指令 (0x0C/0x0D)
```

- 方向键/OK 等其余按键由内核 HOGP 栈直接当标准键盘用，不需要额外驱动
- 语音只在按住语音键期间传输，松手即停（硬件行为，不可更改）
- Linux 下遥控器的返回键、音量键不会被内核丢弃，13 个键全部可用

## 依赖

- Ubuntu 22.04+（或任何 BlueZ + PulseAudio/PipeWire 的桌面）
- 系统包：`libpulse-dev libdbus-1-dev pkg-config build-essential`
- Rust stable（rustup 安装）
- 用户需在 `bluetooth` 和 `input` 组：
  `sudo usermod -aG bluetooth,input $USER`（重新登录生效）

## 构建

```bash
cargo build --release
# 产物：target/release/xiaomi-remote-mic
```

## 使用

1. 在系统蓝牙设置里配对遥控器（首次：长按遥控器「主页 + 菜单」进入配对）
2. 运行：

```bash
# 默认按「小米蓝牙语音遥控器」名称查找
./target/release/xiaomi-remote-mic

# 指定名称片段与增益（-24 ~ 24 dB）
./target/release/xiaomi-remote-mic --gain 6
```

3. 在任意应用（微信输入法、Vokie、Chears、Whisper 客户端等）里把输入设备选为
   **Monitor of Xiaomi-Remote-Mic**，点输入框 → 按住遥控器语音键说话 → 松手出字。

## 参数

| 参数 | 默认 | 说明 |
|---|---|---|
| `--name` | 小米蓝牙语音遥控器 | 蓝牙设备名称匹配片段 |
| `--gain` | 0 | 输出增益 dB，放大人声同时放大底噪，建议 0~12 |
| `--no-gui` | 关 | 不启动键位映射设置窗口 |

## 键位映射

默认运行会弹出「小米遥控器键位映射」窗口（egui）：

- **键值学习**：点击后按遥控器任意键，自动捕获键码并添加配置行
- **识别时间**：双击等待时间 / 长按判定时间 / 按键速度（按住重复间隔），全部按键共用
- 每个键可分别配置 **单击 / 双击 / 长按 / 按住** 四种手势，动作类型：
  - `无`：不处理（该键全部手势都为无时，原样透传给系统，方向键/音量键默认如此）
  - `命令`：启动 shell 命令（如 `firefox`、`gnome-screenshot`）
  - `按键`：注入组合键（如 `ctrl+alt+t`、`super`、`volumeup`、`0x2e`）
  - `常用语`：把文字送入剪贴板后注入 Ctrl+V 粘贴（Wayland 下支持中文）
  - `鼠标`：`up` / `down` / `left` / `right`（可带 `:距离`，如 `left:40`）或 `click`；
    「按住」设为重复执行后可连续移动，按住越久越快（最高 5 倍），松手停止
- **按住**手势模式（对齐原版）：`重复单击`（按住时按按键速度连发单击动作）/
  `模拟按键`（按住期间持续按住该键，松手释放）/ `长按后按住`（达到长按时间后持续按住）
- 互斥规则与原版一致：设置了双击 → 单击稍等区分；设置了长按 → 该键「按住：重复单击」停用
- 语音键（F5）固定为按住说话（PTT），不可映射
- 配置保存在 `~/.config/xiaomi-remote-mic/mapping.toml`，保存立即热生效；
  GUI 顶栏实时显示守护进程按键连接状态

实现细节：程序会 `EVIOCGRAB` 接管遥控器 evdev 设备（避免透传键 + 内核原始键双重输入），
未配置手势的键经 uinput 虚拟键盘 `Xiaomi Remote Keys` 原样转发；程序退出自动释放 grab。

## 环境变量

`RUST_LOG=debug` 输出协议层调试日志。

## 已知边界

- 仅支持遥控器声明 16kHz 编解码（RC001/RC003 默认满足）；8kHz 自动倍频但音质差
- ARN9 固件（型号串含 ARN9）自动切换低半字节优先解码
- 需要图形会话（pactl 依赖用户态音频服务）
