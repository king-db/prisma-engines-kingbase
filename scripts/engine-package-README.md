# @prisma-kb/engine-bundle（V5）

供 Prisma 5 金仓框架构建使用的 Schema Wasm，支持 KES MySQL、Oracle 两种兼容模式。

```sh
npm install @prisma-kb/engine-bundle@legacy5
```

```js
const schema = require('@prisma-kb/engine-bundle/prisma-schema-wasm')
```

V5 使用 5.x 版本和 `legacy5` 标签；V7 使用 7.x 版本和 `latest` 标签。框架发行构建固定完整的包版本。

V5 包不包含 V7 的 Query Compiler。原生 Schema Engine、Query Engine 和 Node-API 查询引擎库通过引擎镜像独立分发。

构建、校验和发布命令见[源码仓库说明](https://github.com/king-db/prisma-engines-kingbase/tree/5.22.0_kingbase)。
