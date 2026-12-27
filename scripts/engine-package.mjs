import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const name = '@prisma-kb/engine-bundle'
const version = process.env.ENGINE_BUNDLE_VERSION
const action = process.argv[2] || 'pack'
const tag = process.env.NPM_DIST_TAG || 'legacy5'
if (!version || !/^5\.22\.0-kb\.[1-9]\d*$/.test(version))
  throw new Error('Set ENGINE_BUNDLE_VERSION to a new 5.22.0-kb.N version')
if (!['pack', 'verify', 'dry-run', 'publish'].includes(action) || process.argv.length > 3)
  throw new Error('Expected pack, verify, dry-run or publish')
if (!/^[a-z][a-z0-9._-]*$/i.test(tag) || tag === 'latest') throw new Error('Use legacy5 or another V5-specific npm tag')
const output = join(root, 'target/engine-package')
const artifact = join(output, 'prisma-kb-engine-bundle-' + version + '.tgz')
const run = (cmd, args, options = {}) => execFileSync(cmd, args, { cwd: root, stdio: 'inherit', ...options })
const manifest = (directory) => JSON.parse(readFileSync(join(directory, 'package.json'), 'utf8'))

function check(directory) {
  const pkg = manifest(directory)
  assert.equal(pkg.name, name)
  assert.equal(pkg.version, version)
  assert.match(pkg.prisma.enginesVersion, /^[a-f0-9]{40}$/)
  const local = createRequire(join(directory, 'package.json'))
  const schema = local(name + '/prisma-schema-wasm')
  assert.equal(local(name + '/package.json').version, version)
  for (const mode of ['mysql', 'oracle']) {
    const model = `datasource db {\n provider = "kingbase-${mode}"\n url = "kingbase-${mode}://localhost/test"\n}\nmodel Example {\n id Int @id\n}\n`
    const dmmf = JSON.parse(schema.get_dmmf(JSON.stringify({ prismaSchema: [['schema.prisma', model]] })))
    assert.equal(dmmf.datamodel.models[0].name, 'Example')
    assert.match(schema.format(model, '{}'), /model Example/)
  }
}

const profile = process.env.WASM_BUILD_PROFILE || 'release'
if (action === 'publish' && profile !== 'release') throw new Error('Publish a release-profile Wasm build')
if (action !== 'verify') {
  run('make', ['build-schema-wasm', 'PROFILE=' + profile, 'SCHEMA_WASM_VERSION=' + version])
  const directory = mkdtempSync(join(tmpdir(), 'prisma5-wasm-pack-'))
  try {
    const schemaDirectory = join(directory, 'prisma-schema-wasm')
    cpSync(join(root, 'target/prisma-schema-wasm'), schemaDirectory, {
      recursive: true,
    })
    const schema = manifest(schemaDirectory)
    assert.equal(schema.version, version)
    schema.private = true
    schema.types = 'src/prisma_schema_build.d.ts'
    delete schema.scripts
    delete schema.publishConfig
    writeFileSync(join(schemaDirectory, 'package.json'), JSON.stringify(schema, null, 2) + '\n')
    const pkg = {
      name,
      version,
      description: 'Schema Wasm for Prisma 5 KingbaseES',
      license: 'Apache-2.0',
      repository: {
        type: 'git',
        url: 'https://github.com/king-db/prisma-engines-kingbase.git',
      },
      prisma: {
        enginesVersion: execFileSync('git', ['rev-parse', 'HEAD'], {
          cwd: root,
          encoding: 'utf8',
        }).trim(),
        wasmBuildProfile: profile,
      },
      exports: {
        './package.json': './package.json',
        './prisma-schema-wasm': {
          types: './prisma-schema-wasm/src/prisma_schema_build.d.ts',
          default: './prisma-schema-wasm/src/prisma_schema_build.js',
        },
        './prisma-schema-wasm/*': './prisma-schema-wasm/*',
      },
      files: ['prisma-schema-wasm', 'README.md', 'LICENSE'],
      publishConfig: { access: 'public' },
    }
    writeFileSync(join(directory, 'package.json'), JSON.stringify(pkg, null, 2) + '\n')
    cpSync(join(root, 'scripts/engine-package-README.md'), join(directory, 'README.md'))
    cpSync(join(root, 'LICENSE'), join(directory, 'LICENSE'))
    check(directory)
    mkdirSync(output, { recursive: true })
    run('npm', ['pack', '--ignore-scripts', '--pack-destination', output], {
      cwd: directory,
    })
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}
const directory = mkdtempSync(join(tmpdir(), 'prisma5-wasm-check-'))
try {
  writeFileSync(join(directory, 'package.json'), '{"private":true}')
  run('npm', ['install', '--ignore-scripts', '--no-audit', '--no-fund', '--package-lock=false', artifact], {
    cwd: directory,
  })
  check(join(directory, 'node_modules/@prisma-kb/engine-bundle'))
  if (
    action === 'publish' &&
    manifest(join(directory, 'node_modules/@prisma-kb/engine-bundle')).prisma.wasmBuildProfile !== 'release'
  ) {
    throw new Error('Publish a release-profile Wasm build')
  }
} finally {
  rmSync(directory, { recursive: true, force: true })
}
console.log(artifact)
if (['publish', 'dry-run'].includes(action)) {
  run('npm', ['publish', artifact, '--access', 'public', '--tag', tag, ...(action === 'dry-run' ? ['--dry-run'] : [])])
}
