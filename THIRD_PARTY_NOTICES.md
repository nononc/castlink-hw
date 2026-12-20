# 第三方声明

本项目以 GNU Affero 通用公共许可证第 3 版发布，见 [LICENSE](LICENSE)。仓库内不包含第三方的源码；
所依赖的 Rust 包在构建时由 Cargo 获取，版本锁定在 `Cargo.lock`。

## 依赖

下表列出 `Cargo.lock` 中的全部第三方包及其各自声明的许可。可以接受的许可是 MIT、Apache-2.0、BSD-3-Clause、ISC 与
Unicode-3.0：许可表达式中由 `OR` 连接的各项有一项可以接受即可，由 `AND` 连接的各项须全部可以接受。
门禁核对此表与 `Cargo.lock` 一致，并核对每个包的许可可以接受。依赖有增减或升级时，用以下命令重新生成此表：

```sh
tools/toolchain.sh cargo run --package xtask -- notices --table
```

| 名称 | 版本 | 许可 |
| --- | --- | --- |
| `aead` | 0.6.1 | MIT OR Apache-2.0 |
| `aes` | 0.9.4 | MIT OR Apache-2.0 |
| `aes-gcm` | 0.11.1 | Apache-2.0 OR MIT |
| `autocfg` | 1.5.2 | Apache-2.0 OR MIT |
| `base16ct` | 0.2.0 | Apache-2.0 OR MIT |
| `base16ct` | 1.0.0 | Apache-2.0 OR MIT |
| `base64ct` | 1.8.3 | Apache-2.0 OR MIT |
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 |
| `block-buffer` | 0.10.4 | MIT OR Apache-2.0 |
| `block-buffer` | 0.12.2 | MIT OR Apache-2.0 |
| `bumpalo` | 3.20.4 | MIT OR Apache-2.0 |
| `bytes` | 1.12.2 | MIT |
| `cc` | 1.15.0 | MIT OR Apache-2.0 |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 |
| `chacha20` | 0.10.2 | MIT OR Apache-2.0 |
| `chacha20poly1305` | 0.11.0 | Apache-2.0 OR MIT |
| `cipher` | 0.5.2 | MIT OR Apache-2.0 |
| `cmov` | 0.5.4 | Apache-2.0 OR MIT |
| `const-oid` | 0.10.3 | Apache-2.0 OR MIT |
| `const-oid` | 0.9.6 | Apache-2.0 OR MIT |
| `cpubits` | 0.1.1 | MIT OR Apache-2.0 |
| `cpufeatures` | 0.2.17 | MIT OR Apache-2.0 |
| `cpufeatures` | 0.3.2 | MIT OR Apache-2.0 |
| `crypto-bigint` | 0.5.5 | Apache-2.0 OR MIT |
| `crypto-bigint` | 0.7.12 | Apache-2.0 OR MIT |
| `crypto-common` | 0.1.6 | MIT OR Apache-2.0 |
| `crypto-common` | 0.2.2 | MIT OR Apache-2.0 |
| `crypto-primes` | 0.7.2 | Apache-2.0 OR MIT |
| `ctr` | 0.10.1 | MIT OR Apache-2.0 |
| `ctutils` | 0.4.9 | Apache-2.0 OR MIT |
| `curve25519-dalek` | 5.1.0 | BSD-3-Clause |
| `curve25519-dalek-derive` | 0.1.1 | MIT/Apache-2.0 |
| `der` | 0.7.10 | Apache-2.0 OR MIT |
| `der` | 0.8.3 | Apache-2.0 OR MIT |
| `digest` | 0.10.7 | MIT OR Apache-2.0 |
| `digest` | 0.11.3 | MIT OR Apache-2.0 |
| `ecdsa` | 0.16.9 | Apache-2.0 OR MIT |
| `ecdsa` | 0.17.1 | Apache-2.0 OR MIT |
| `ed25519` | 3.0.0 | Apache-2.0 OR MIT |
| `ed25519-dalek` | 3.0.0 | BSD-3-Clause |
| `elliptic-curve` | 0.13.8 | Apache-2.0 OR MIT |
| `elliptic-curve` | 0.14.3 | Apache-2.0 OR MIT |
| `endi` | 1.1.1 | MIT |
| `errno` | 0.3.15 | MIT OR Apache-2.0 |
| `ff` | 0.13.1 | MIT/Apache-2.0 |
| `ff` | 0.14.0 | MIT/Apache-2.0 |
| `fiat-crypto` | 0.3.0 | MIT OR Apache-2.0 OR BSD-1-Clause |
| `find-msvc-tools` | 0.1.18 | MIT OR Apache-2.0 |
| `futures-core` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-task` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-util` | 0.3.34 | MIT OR Apache-2.0 |
| `generic-array` | 0.14.9 | MIT |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 |
| `getrandom` | 0.4.4 | MIT OR Apache-2.0 |
| `ghash` | 0.6.0 | Apache-2.0 OR MIT |
| `group` | 0.13.0 | MIT/Apache-2.0 |
| `group` | 0.14.0 | MIT/Apache-2.0 |
| `hex` | 0.4.3 | MIT OR Apache-2.0 |
| `hkdf` | 0.13.0 | MIT OR Apache-2.0 |
| `hmac` | 0.12.1 | MIT OR Apache-2.0 |
| `hmac` | 0.13.0 | MIT OR Apache-2.0 |
| `hybrid-array` | 0.4.16 | MIT OR Apache-2.0 |
| `inout` | 0.2.6 | MIT OR Apache-2.0 |
| `itoa` | 1.0.19 | MIT OR Apache-2.0 |
| `js-sys` | 0.3.107 | MIT OR Apache-2.0 |
| `libc` | 0.2.191 | MIT OR Apache-2.0 |
| `libm` | 0.2.16 | MIT |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `log` | 0.4.35 | MIT OR Apache-2.0 |
| `md-5` | 0.11.0 | MIT OR Apache-2.0 |
| `memchr` | 2.8.4 | Unlicense OR MIT |
| `mio` | 1.2.6 | MIT |
| `num-traits` | 0.2.19 | MIT OR Apache-2.0 |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 |
| `opus-rs` | 0.1.42 | BSD-3-Clause |
| `p256` | 0.13.2 | Apache-2.0 OR MIT |
| `p256` | 0.14.0 | Apache-2.0 OR MIT |
| `p384` | 0.14.0 | Apache-2.0 OR MIT |
| `paste` | 1.0.15 | MIT OR Apache-2.0 |
| `pem-rfc7468` | 1.0.0 | Apache-2.0 OR MIT |
| `pin-project-lite` | 0.2.19 | Apache-2.0 OR MIT |
| `pkcs1` | 0.8.0 | Apache-2.0 OR MIT |
| `pkcs8` | 0.11.0 | Apache-2.0 OR MIT |
| `poly1305` | 0.9.1 | Apache-2.0 OR MIT |
| `polyval` | 0.7.3 | Apache-2.0 OR MIT |
| `primefield` | 0.14.0 | Apache-2.0 OR MIT |
| `primeorder` | 0.13.6 | Apache-2.0 OR MIT |
| `primeorder` | 0.14.0 | Apache-2.0 OR MIT |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 |
| `quote` | 1.0.47 | MIT OR Apache-2.0 |
| `r-efi` | 7.2.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| `rand_core` | 0.10.1 | MIT OR Apache-2.0 |
| `rand_core` | 0.6.4 | MIT OR Apache-2.0 |
| `rfc6979` | 0.4.0 | Apache-2.0 OR MIT |
| `rfc6979` | 0.6.0 | Apache-2.0 OR MIT |
| `ring` | 0.17.14 | Apache-2.0 AND ISC |
| `rsa` | 0.10.0 | MIT OR Apache-2.0 |
| `rustc_version` | 0.4.1 | MIT OR Apache-2.0 |
| `rustix` | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `rustls` | 0.23.49 | Apache-2.0 OR ISC OR MIT |
| `rustls-pki-types` | 1.16.0 | MIT OR Apache-2.0 |
| `rustls-rustcrypto` | 0.1.0-pre.0 | MIT OR Apache-2.0 |
| `rustls-webpki` | 0.103.17 | ISC |
| `rustversion` | 1.0.23 | MIT OR Apache-2.0 |
| `sec1` | 0.7.3 | Apache-2.0 OR MIT |
| `sec1` | 0.8.1 | Apache-2.0 OR MIT |
| `semver` | 1.0.28 | MIT OR Apache-2.0 |
| `serde` | 1.0.230 | MIT OR Apache-2.0 |
| `serde_core` | 1.0.230 | MIT OR Apache-2.0 |
| `serde_derive` | 1.0.230 | MIT OR Apache-2.0 |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 |
| `serde_repr` | 0.1.21 | MIT OR Apache-2.0 |
| `serdect` | 0.4.3 | Apache-2.0 OR MIT |
| `sha1` | 0.11.0 | MIT OR Apache-2.0 |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 |
| `sha2` | 0.11.3 | MIT OR Apache-2.0 |
| `shlex` | 2.0.1 | MIT OR Apache-2.0 |
| `signature` | 2.2.0 | Apache-2.0 OR MIT |
| `signature` | 3.0.0 | Apache-2.0 OR MIT |
| `slab` | 0.4.12 | MIT |
| `socket2` | 0.6.7 | MIT OR Apache-2.0 |
| `spin` | 0.10.1 | MIT |
| `spki` | 0.8.1 | Apache-2.0 OR MIT |
| `subtle` | 2.6.1 | BSD-3-Clause |
| `syn` | 2.0.119 | MIT OR Apache-2.0 |
| `syn` | 3.0.10 | MIT OR Apache-2.0 |
| `typenum` | 1.20.1 | MIT OR Apache-2.0 |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `universal-hash` | 0.6.1 | MIT OR Apache-2.0 |
| `untrusted` | 0.9.0 | ISC |
| `uuid` | 1.29.3 | Apache-2.0 OR MIT |
| `version_check` | 0.9.5 | MIT/Apache-2.0 |
| `wasi` | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `wasm-bindgen` | 0.2.130 | MIT OR Apache-2.0 |
| `wasm-bindgen-macro` | 0.2.130 | MIT OR Apache-2.0 |
| `wasm-bindgen-macro-support` | 0.2.130 | MIT OR Apache-2.0 |
| `wasm-bindgen-shared` | 0.2.130 | MIT OR Apache-2.0 |
| `windows-link` | 0.2.1 | MIT OR Apache-2.0 |
| `windows-sys` | 0.52.0 | MIT OR Apache-2.0 |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 |
| `windows-targets` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_aarch64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_aarch64_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_gnu` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_gnu` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `winnow` | 1.0.5 | MIT |
| `wnaf` | 0.14.1 | Apache-2.0 OR MIT |
| `x25519-dalek` | 3.0.0 | BSD-3-Clause |
| `zbus` | 6.7.0 | MIT |
| `zbus_macros` | 6.7.0 | MIT |
| `zbus_utils` | 6.2.0 | MIT |
| `zcheapstr` | 1.4.0 | MIT |
| `zeroize` | 1.9.2 | Apache-2.0 OR MIT |
| `zmij` | 1.0.23 | MIT |

## 参照其他开源项目写成的源文件

下列源文件实现的线上格式参照了其他开源项目中的实现。各文件的开头均已注明。

- `crates/proto-carplay/src/screen.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayScreenStream/ScreenStream.swift` 写成。该文件注明其中一部分代码改写自
  CarWithin（<https://github.com/xmz28/CarWithin>）的 `Sources/TDSCarKitCore/ScreenStream.swift`，
  后者的文件头原文如下：

  ```text
  // SPDX-License-Identifier: GPL-3.0-or-later
  // AirPlay screen framing adapted from PlayPort ScreenStream.kt.
  ```

- `crates/proto-carplay/src/audio.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayScreenStream/AudioStream.swift` 写成。该文件注明其中一部分代码改写自
  CarWithin（<https://github.com/xmz28/CarWithin>）的 `Sources/TDSCarKitCore/AudioStream.swift`，
  后者的文件头原文如下：

  ```text
  // SPDX-License-Identifier: GPL-3.0-or-later
  // AirPlay RTP audio layout adapted from PlayPort AudioStream.kt.
  ```

  `crates/proto-carplay/tests/audio.rs` 中的对照值取自 CastLink 的
  `Tests/CarPlayScreenStreamTests/AudioStreamReferenceVectorTests.swift`。

- `crates/proto-carplay/src/control.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverControl.swift` 写成，
  `crates/proto-carplay/tests/control.rs` 中的对照值取自 CastLink 的
  `Tests/CarPlayReceiverControlTests/ControlChannelReferenceBytesTests.swift`。这两个文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/attest.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Experimental/CarPlaySameDevice/CarPlayAuthSetupResponder.swift` 写成，其中的对照值取自 CastLink 的
  `Tests/CarPlaySameDeviceTests/AuthSetupReferenceBytesTests.swift`。前一个文件的开头没有声明；CastLink 的
  `THIRD_PARTY_NOTICES.md` 记载其中请求的核对、两把密钥与摘要的派生、应答的布局改写自
  CarWithin（<https://github.com/xmz28/CarWithin>）的 `Sources/TDSCarKitCore/MFiSAP.swift`，后者的文件头原文如下：

  ```text
  // SPDX-License-Identifier: GPL-3.0-or-later
  // Native Swift adaptation of the MFiSAP message construction described by
  // PlayPort / DiPlay / xcertplay's MfiSapAuthSetup.kt. See THIRD_PARTY_NOTICES.txt.
  ```

- `crates/link-http/src/websocket.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/WebSocketCodec/WebSocketFrame.swift` 与 `WebSocketHandshake.swift` 写成。
  `crates/browser-receiver/src/` 之下的 `wire.rs`、`fmp4.rs`、`sink.rs` 分别参照 CastLink 的
  `Sources/Sinks/BrowserReceiver/` 之下的 `BrowserWire.swift`、`Fmp4Muxer.swift`，以及 `BrowserReceiverSession.swift`
  与 `BrowserHTTPListener.swift` 写成；`page.html` 改写自同一目录的 `BrowserReceiverPage.swift` 中的页面：
  脚本沿用原文，除去了其中的说明，显示的文字改为针对转接盒。`crates/browser-receiver/tests/fmp4.rs` 与
  `tests/sink.rs` 中的参数集与配置记录取自 CastLink 的 `Tests/BrowserReceiverTests/H264Fixtures.swift`。
  这些文件没有改写自其他项目的声明，CastLink 的 `THIRD_PARTY_NOTICES.md` 中也没有相应的记载。

- `crates/proto-carplay/src/events.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/MediaSources/CarPlayLoopback/EventBox.swift` 写成。该文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/hid.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverInfo.swift`（四份描述符、触控报告）与
  `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift`（按键与旋钮的报告）写成。前一个文件注明
  其中的四份描述符与触控报告的字节改写自 CarWithin（<https://github.com/xmz28/CarWithin>）的
  `App/CarPlayInfo.swift`，后者的文件头原文如下：

  ```text
  // SPDX-License-Identifier: GPL-3.0-or-later
  // Capability profile adapted from PlayPort AirPlayInfoPlist/AirPlayHid.
  ```

  `crates/proto-carplay/tests/hid.rs` 中的对照值取自 CastLink 的
  `Tests/CastLinkCoreTests/CarPlayEventChannelReferenceTests.swift`。

- `crates/proto-carplay/src/info.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverInfo.swift` 写成。该文件注明其中的音频格式表改写自
  CarWithin（<https://github.com/xmz28/CarWithin>）的 `App/CarPlayInfo.swift`，后者的文件头原文见上文
  `hid.rs` 条目；此处沿用的是该表中各种用途的清单，以及各项所列的 Opus 的格式，未压缩的格式改为按计划填写。
  `crates/proto-carplay/tests/info.rs` 中对照的文本取自 CastLink 的
  `Tests/CarPlayReceiverControlTests/CarPlayReceiverInfoReferenceTests.swift`，声音的两行除外。

- `crates/proto-carplay/src/keyframes.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/MediaSources/CarPlayLoopback/KeyframeChaser.swift` 写成。该文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/modes.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayReceiverControl/CarPlayModes.swift` 与同一目录下 `CarPlayReceiverInfo.swift`
  中描述初始模式的部分写成。前一个文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/plist.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/BinaryPlist/BinaryPlist.swift` 写成。该文件没有改写自其他项目的声明。
  `crates/proto-carplay/tests/plist.rs` 中的字节对照由 Python 标准库的 `plistlib` 生成。

- `crates/proto-carplay/src/receiver.rs` 与同名目录中的各个文件参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift` 与同目录的 `CallDesk.swift`、
  `MicrophoneDesk.swift` 写成；麦克风的声音编码为 Opus 时每包的时长与码率参照 CastLink 的
  `Sources/Experimental/CarPlaySameDeviceApple/AppleCarPlayAudioEncoder.swift`。`crates/proto-carplay/src/phone.rs` 是按手机一侧的行为实现的虚拟 iPhone，
  供仿真与用例使用，其中各步的先后、建立会话时携带的各项与提议的功能参照 CastLink 的
  `Sources/Simulation/VirtualCarPlayPhone.swift`。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/rtsp.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/RTSPMessage/RTSPMessage.swift` 写成，`crates/proto-carplay/tests/rtsp.rs` 中的报文
  取自 CastLink 的 `Tests/RTSPMessageTests/RTSPMessageTests.swift`。这两个文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/pairing.rs` 与 `crates/proto-carplay/src/pairing/` 下的各文件参照 CastLink
  （<https://github.com/nononc/castlink>，AGPL-3.0）的 `Sources/Protocols/CarPlayPairing/` 下的
  `PairSetupServer.swift`、`PairVerifyServer.swift`，`Sources/Protocols/CarPlayCrypto/` 下的
  `CarPlaySetupCrypto.swift`、`CarPlayVerifyCrypto.swift`，与 `Sources/Protocols/TLV8/PairingTLV.swift` 写成；
  `crates/proto-carplay/tests/pairing.rs` 中的对照值取自 CastLink 的
  `Tests/CarPlayCryptoTests/PairingReferenceBytesTests.swift`。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/secure.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayCrypto/HAPSecureSession.swift` 写成，两条通道各自的密钥用途取自 CastLink 的
  `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverControl.swift` 与
  `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift`；`crates/proto-carplay/tests/secure.rs`
  中的对照值取自 CastLink 的 `Tests/CarPlayCryptoTests/PairingReferenceBytesTests.swift` 与
  `Tests/CastLinkCoreTests/CarPlayEventChannelReferenceTests.swift`。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/srp.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/CarPlayCrypto/SRP6aClient.swift` 写成，`crates/proto-carplay/tests/srp.rs` 中的对照值
  取自 CastLink 的 `Tests/CarPlayCryptoTests/` 下的 `SRP6aClientTests.swift` 与
  `SRPReferenceVectorTests.swift`。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/streams.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift`、`CarPlayMediaHooks.swift` 与
  `Sources/Experimental/CarPlaySameDevice/CarPlayUDPAudioReceiver.swift` 写成。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/timing.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Experimental/CarPlaySameDevice/CarPlayMediaTiming.swift` 写成，`crates/proto-carplay/tests/timing.rs`
  中的对照值取自 CastLink 的 `Tests/CarPlaySameDeviceTests/AudioAndTimingReferenceVectorTests.swift`。
  这两个文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/tlv8.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/TLV8/TLV8.swift` 写成，`crates/proto-carplay/tests/tlv8.rs` 中的字节取自 CastLink 的
  `Tests/TLV8Tests/`。这些文件没有改写自其他项目的声明。

- `crates/proto-carplay/src/touch.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/MediaSources/CarPlayLoopback/EventBox.swift` 中记录触点的部分写成。该文件没有改写自其他项目的声明。

- `crates/link-iap2/src/packet.rs`、`control.rs`、`accessory.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Experimental/CarPlaySameDevice/IAP2LinkCodec.swift` 写成，`crates/link-iap2/src/session.rs` 参照同一目录下的
  `IAP2AccessorySession.swift` 写成。这两个文件没有改写自其他项目的声明，其中注明链路包的布局、识别报文中型号与厂商
  两项的取值、对重置链路的判定依据 CarWithin（<https://github.com/xmz28/CarWithin>）的流程。
  `crates/link-iap2/tests/reference.rs` 与 `tests/exact.rs` 中的参照字节取自 CastLink 的
  `Tests/CarPlaySameDeviceTests/IAP2ReferenceBytesTests.swift`。

- `crates/proto-easyconn/src/ble/wire.rs`、`message.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnBluetoothLink.swift`、`EasyConnBluetoothNet.swift` 写成，
  `crates/proto-easyconn/tests/ble_wire.rs`、`ble_message.rs` 中的字节对照取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnBluetoothLinkTests.swift`、`EasyConnBluetoothNetTests.swift` 与
  `Tests/CastLinkCoreTests/EasyConnBluetoothProbeTests.swift`。这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/ble/negotiator.rs` 的步骤与各个时限参照 CastLink 的
  `Sources/Protocols/EasyConnProtocol/EasyConnBluetoothProbe.swift`、`Sources/CastLinkPorts/BluetoothProbe.swift`、
  `BluetoothCarConnect.swift` 与 `Sources/Sinks/EasyConnSink/EasyConnBluetoothProbeScript.swift`；
  `car.rs` 的行为参照 CastLink 的 `Sources/Simulation/VirtualEasyConnBluetoothCar.swift`。
  这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/business.rs`、`command.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnFraming.swift`、`ChannelReader.swift`、`EasyConnCommand.swift` 写成，
  `crates/proto-easyconn/tests/business.rs`、`command.rs` 中的字节对照取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnFramingTests.swift`、`EasyConnCommandTableTests.swift`。
  这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/client_info.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnClientInfo.swift`、`EasyConnPhoneInfo.swift` 写成，
  `crates/proto-easyconn/tests/client_info.rs` 中的字节对照取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnClientInfoTests.swift`。这两个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/capture.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnCapture.swift` 写成，`crates/proto-easyconn/tests/capture.rs`
  中的字节布局取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnFramingTests.swift`。
  这两个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/sink.rs` 与同名目录中的各个文件参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Sinks/EasyConnSink/EasyConnReverseSink.swift` 写成（参照其中以下部分：握手、回执规则、尺寸协商、
  拉帧式供帧、触控与按键、声音、车机的声音焦点、画面通路断开与恢复的处置及其时限、
  车机麦克风的开录、回执与停录）；车机久无动静时按掉线结束的两个时限取自 CastLink 的
  `Sources/Sinks/EasyConnSink/EasyConnLiveness.swift`。
  `crates/proto-easyconn/src/head_unit.rs` 是按车机一侧的行为实现的虚拟车机，供仿真使用，其中应答邀请的行为
  与两种心跳的间隔参照 CastLink 的 `Sources/Simulation/VirtualEasyConnCar.swift`。
  这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/audio.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnAudio.swift`（三种包的读写）与
  `Sources/Sinks/EasyConnSink/AudioSender.swift`（各路声音走哪条音轨、按先后发、积压的上限、
  起播之前垫入的静音及其各个时限）写成，
  `crates/proto-easyconn/tests/audio.rs` 中的取值取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnAudioTests.swift`。这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/microphone.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnMicUplink.swift` 写成，`crates/proto-easyconn/tests/microphone.rs`
  中的取值取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnMicUplinkTests.swift`。
  这两个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/status.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnCarStatus.swift` 写成，`crates/proto-easyconn/tests/status.rs`
  中的取值取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnCarStatusTests.swift`。
  这两个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/invite.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Sinks/EasyConnSink/EasyConnReverseSink.swift`（邀请的步骤与各个时限）与
  `Sources/Protocols/EasyConnProtocol/EasyConnInvite.swift`（手机种类的写法）写成，
  `crates/proto-easyconn/tests/invite.rs` 中手机种类的取值取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnInviteTests.swift`。这几个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/discovery.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnDiscovery.swift`（服务的类型、邀请端口的取法）写成，
  `crates/proto-easyconn/tests/discovery.rs` 与 `crates/link-mdns/tests/browser.rs` 中车机公布的各项的样本取自
  CastLink 的 `Tests/EasyConnProtocolTests/EasyConnDiscoveryTests.swift`。这两个文件没有改写自其他项目的声明。

- `crates/proto-easyconn/src/touch.rs` 参照 CastLink（<https://github.com/nononc/castlink>，AGPL-3.0）的
  `Sources/Protocols/EasyConnProtocol/EasyConnTouch.swift` 写成，只参照其中控制端口命令 `0x20` 与键码表；
  `crates/proto-easyconn/tests/touch.rs` 中的取值取自 CastLink 的
  `Tests/EasyConnProtocolTests/EasyConnTouchTests.swift`。CastLink 的该文件注明其中两处（业务端口命令 `0x40010`
  的解码、坐标反映射）改写自 DashCast.Ford，此处未使用这两部分。

- `crates/proto-carlife/src/` 之下的 `wire.rs`、`message.rs` 与 `crates/message-coding/src/lib.rs` 分别参照 CastLink
  （<https://github.com/nononc/castlink>，AGPL-3.0）的 `Sources/Protocols/CarLifeProtocol/` 之下的
  `CarLifeFraming.swift`、`CarLifeSession.swift`、`CarLifeProto.swift` 写成。其中前两个文件的开头注明
  其做法对照 CarWithin 与 OpenXPlay 的实现；CastLink 的 `THIRD_PARTY_NOTICES.md` 记载这三个文件改写自
  CarWithin（<https://github.com/xmz28/CarWithin>）的 `App/CarLifeOutput.swift`，后者的文件头原文如下：

  ```text
  // SPDX-FileCopyrightText: 2026 OpenXPlay.org
  // SPDX-License-Identifier: AGPL-3.0-only
  // Swift port of OpenXPlay-Stream kotlin/carlife (CarlifeFraming, Proto, CarlifeCrypto, CarlifeInput,
  // CarlifeSession, CarlifeOutput, ReceiverProfile). Experimental; see THIRD_PARTY_NOTICES.txt.
  ```

  同一目录之下的 `cipher.rs`、`key.rs`、`auth.rs` 分别参照 CastLink 的 `CarLifeContentCipher.swift`、
  `CarLifeKeyExchange.swift`、`CarLifeAuth.swift` 写成，`crates/proto-carlife/tests/auth.rs` 中的一组对照值取自
  CastLink 的 `Tests/CarLifeProtocolTests/CarLifeProtocolTests.swift`。这几个文件没有改写自其他项目的声明，
  CastLink 的 `THIRD_PARTY_NOTICES.md` 中也没有相应的记载。

  同一目录之下的 `sink.rs` 及其子模块（握手各步的先后、画面通道上的心跳、画面的缓存与对关键帧的请求）参照上述
  `CarLifeSession.swift` 与 CastLink 的 `Sources/Sinks/CarLifeSink/CarLifeSinkSession.swift` 写成，`car.rs`
  （各个版本的车机对参数集的处理）参照前者，`head_unit.rs` 中认证的一步参照 CastLink 的
  `Sources/Simulation/VirtualCarLifeCar.swift`，`beacon.rs`（数据报发出的间隔与内容）参照 CastLink 的
  `Sources/Protocols/CarLifeProtocol/CarLifeDiscovery.swift`。后三个 Swift 文件没有改写自其他项目的声明，
  CastLink 的 `THIRD_PARTY_NOTICES.md` 中也没有相应的记载；`CarLifeSession.swift` 的注释说明其做法对照
  CarWithin 的实现。

- `crates/proto-carlife/src/` 之下的 `wire.rs`（12 字节的包头中的时间戳、消息号中表示发送一方的一位）、
  `message.rs`（各个消息号、正文中各字段的编号、车机各项功能的名称、按键的键码）、`cipher.rs`（加密所及的范围）、
  `key.rs`（车机保存密钥的方式）、`car.rs`（功能表中各项的取值、保存参数集的车机）、`video.rs`（车机对一帧的
  要求）、`sink.rs` 及其子模块（车机对各条消息的处理、内容加密生效的时刻、声音与麦克风的通路、声音的焦点、
  触控与按键、车机凭画面通道判断手机是否仍在、各种消息的长度上限）、`beacon.rs`（车机等待数据报的端口与
  它对数据报的处理）与 `head_unit.rs` 及其子模块（车机一侧各步的先后、对画面的处理与对数据报的处理）另参照
  Apollo-DuerOS（<https://github.com/ApolloAuto/apollo-DuerOS>，Apache-2.0）中的 `CarLife-Android-Vehicle`
  与 `CarLife-Vehicle-Lib` 写成。该项目实现的是车机一侧；此处的 `head_unit.rs` 及其子模块是按它的行为另行写成的
  虚拟车机，其余各文件实现的是与之相对的手机一侧。其源文件的文件头中的版权与许可声明如下，年份因文件而异：

  ```text
  Copyright 2017 The Baidu Authors. All Rights Reserved.
  Licensed under the Apache License, Version 2.0 (the "License");
  ```

- `crates/link-usbmux/src/packet.rs`、`wire.rs`、`device.rs`、`host.rs` 参照 usbmuxd
  （<https://github.com/libimobiledevice/usbmuxd>）的 `src/device.c` 写成。usbmuxd 实现的是主机一侧；
  此处的 `device.rs` 实现的是与之相对的设备一侧，`host.rs` 是按它的行为实现、仅供测试使用的主机一侧。
  该文件的文件头中的版权与许可声明如下：

  ```text
  Copyright (C) 2009 Hector Martin "marcan" <hector@marcansoft.com>
  Copyright (C) 2014 Mikkel Kamstrup Erlandsen <mikkel.kamstrup@xamarin.com>
  SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only
  ```

- `crates/proto-androidauto/src/` 之下的 `wire.rs`（帧头、各个标志、消息在一帧所能承载之处的拆分、加密的帧中
  各项长度的含义）参照 aasdk（<https://github.com/opencardev/aasdk>，GPL-3.0-or-later）的 `src/Messenger/` 之下的
  `FrameHeader.cpp`、`FrameSize.cpp`、`MessageInStream.cpp` 与 `MessageOutStream.cpp` 写成；`message.rs`
  （各个消息号、正文中各字段的编号与各项取值）参照 aa-proxy-rs（<https://github.com/aa-proxy/aa-proxy-rs>，GPL-2.0）的
  `src/protos/protos.proto` 与 aasdk 的 `src/Channel/` 写成；`source.rs`（版本、握手与各项服务的先后，握手的字节
  装在控制通道的消息中、握手中车机是发起的一方，哪些消息不加密，各条通道上各条消息的往来与对每一段数据的确认）
  参照 aasdk 的 `src/Channel/` 与 `src/Messenger/Cryptor.cpp` 写成，其中请求关键帧的做法（接连告知两种画面的焦点）
  参照 aa-proxy-rs 的 `src/display.rs`，声音的未确认段数上限取自 android-auto
  （<https://github.com/uglyoldbob/android-auto>，LGPL-3.0-or-later）的 `src/mediaaudio.rs`。
  上述各项目实现的是车机一侧，或居于车机与手机之间；此处的 `phone.rs` 是按手机一侧的行为另行写成的虚拟手机，
  供仿真与用例使用。各文件沿用的是线上的格式与往来的次序，没有沿用其中的代码。aasdk 的源文件的文件头中的
  版权与许可声明如下，署名因文件而异；aa-proxy-rs 与 android-auto 的源文件没有文件头，许可见各自的 `Cargo.toml`：

  ```text
  // This file is part of aasdk library project.
  // Copyright (C) 2018 f1x.studio (Michal Szwaj)
  // Copyright (C) 2024 CubeOne (Simon Dean - simon.dean@cubeone.co.uk)
  //
  // aasdk is free software: you can redistribute it and/or modify
  // it under the terms of the GNU General Public License as published by
  // the Free Software Foundation; either version 3 of the License, or
  // (at your option) any later version.
  ```

  `crates/proto-androidauto/src/secure/provider.rs`（把 RustCrypto 的各个包接入 rustls 规定的接口：握手的消息
  加密时随机数与附加数据的构成，密钥交换与签名的接入）参照 rustls-rustcrypto
  （<https://github.com/RustCrypto/rustls-rustcrypto>，MIT OR Apache-2.0）的 `src/` 写成；
  `crates/proto-androidauto/tests/secure.rs` 以该包充当握手的另一方，核对二者互通。

- `crates/audio-coding/tests/support/reference.rs` 中的各个包与对照的采样由 libopus
  （<https://opus-codec.org>，BSD-3-Clause）经 FFmpeg 对一段正弦波编码、解码生成。
