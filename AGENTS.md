# uni-api 仓库工作规则

- 本仓库所有修改一律直接提交到 `main` 分支并推送，不新建任何 feature 分支。
- 提交信息使用中文，功能修改拆分为原子提交。
- 改配置（`api.yaml`）热重载即生效；改代码（`src/`）需 `cargo test` 通过后重建 `uni-api:source-local` 镜像并重启容器。
- `api.yaml` 与 `.env` 含真实密钥，已被 .gitignore 忽略，严禁提交或回显内容。
