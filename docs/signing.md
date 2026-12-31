# 签名与 Release 构建

本仓库使用自有的 release 签名密钥，用于给 Magisk APK 签名，并把同一张证书编译进 `magiskd` 的 `TRUSTED_CERT`（见 `build.py` 的 `dump_flags_native()` 与 `native/src/core/package.rs` 的 `check_apk()`），从而让 release 构建的管理器签名校验能通过。

## 密钥文件

| 项目 | 值 |
| --- | --- |
| 路径 | `keystore/release.keystore`（PKCS12） |
| Alias | `magisk` |
| 算法 | RSA 4096 / SHA256withRSA |
| 有效期 | 2026-12-31 ~ 2056-12-23（10950 天） |
| 证书 SHA-256 | `BC:9D:18:93:70:2D:BB:6D:B1:3E:A8:CB:F7:1C:6E:33:A4:41:D8:81:DC:4F:60:D5:C3:AB:DA:AC:33:22:7F:FF` |

密码不提交到仓库，只保存在本地 `config.prop`（该文件在 `.gitignore` 中）：

```properties
keyStore=keystore/release.keystore
keyStorePass=<密码>
keyAlias=magisk
keyPass=<密码>
```

> 注意：`keystore/release.keystore` 是**私钥**，仓库一旦公开，任何拿到它并知道密码的人都能签出被 `TRUSTED_CERT` 信任的 APK。如果仓库要公开，建议把仓库改为私有，或把 keystore 与密码迁移到 GitHub Actions Secrets，仓库里只保留模板。
> 更换密钥后必须重新编译原生部分（`./build.py native` 及 `./build.py -r native`），因为 `TRUSTED_CERT` 在编译期注入 `magiskd`。

## 构建签名版

需要 JDK 25 与 Android SDK（含 `platforms;android-37.1`、`build-tools;37.0.0`），环境变量 `ANDROID_HOME` 指向 SDK：

```bash
export ANDROID_HOME=/path/to/android-sdk
./build.py -r native     # 重新编译原生组件，注入 TRUSTED_CERT
./build.py -r app        # 产出 out/app-release.apk（release 签名）
```

`build.py` 通过 `-PconfigPath=config.prop` 把签名配置传给 Gradle，`app/build-logic` 读取 `keyStore`/`keyStorePass`/`keyAlias`/`keyPass` 生成 signingConfig 并配置给 debug 与 release 两个 buildType；未配置时退回 Android debug 签名。

校验 APK 签名：

```bash
apksigner verify --print-certs out/app-release.apk
```

SHA-256 应与上表的证书指纹一致。

## 在 CI 中使用

GitHub Actions 中不要把 keystore 明文放进仓库或日志，改为：

1. 将 `keystore/release.keystore` 以 base64 存入仓库 Secret（例如 `KEYSTORE_BASE64`），密码、alias 分别存入 `KEYSTORE_PASS`、`KEY_ALIAS`、`KEY_PASS`；
2. workflow 里解码生成 `config.prop` 后执行 `./build.py -r all`；
3. 构建结束后清理生成的 keystore 与 `config.prop`。
