import { defineConfig } from "vite-plus"

const ignorePatterns = [
  "**/.cache/**",
  "**/.output/**",
  "**/.tanstack/**",
  "**/.turbo/**",
  "**/coverage/**",
  "**/dist/**",
  "**/node_modules/**",
  "**/playwright-report/**",
  "**/routeTree.gen.ts",
  "**/test-results/**",
  "target/**",
]

const vitestImportPatterns = [
  {
    regex: "^(vitest|@vitest/browser)(/|-|$)",
    message: "Import Vitest through vite-plus: vite-plus/test.",
  },
]

export default defineConfig({
  lint: {
    plugins: [
      "eslint",
      "typescript",
      "unicorn",
      "oxc",
      "import",
      "react",
      "vitest",
      "promise",
      "node",
    ],
    categories: {
      correctness: "error",
    },
    options: {
      typeAware: false,
      typeCheck: false,
    },
    env: {
      builtin: true,
      es2026: true,
    },
    ignorePatterns: [
      ...ignorePatterns,
      "apps/web/src/components/ui/**",
      "fixtures/**",
    ],
    rules: {
      eqeqeq: ["error", "always"],
      "no-debugger": "error",
      "prefer-const": "error",
      "promise/no-callback-in-promise": "off",
      "react/react-in-jsx-scope": "off",
      "typescript/consistent-type-imports": [
        "error",
        { prefer: "type-imports", fixStyle: "separate-type-imports" },
      ],
      "typescript/no-explicit-any": "error",
      "typescript/no-import-type-side-effects": "error",
      "typescript/no-unused-vars": [
        "error",
        {
          vars: "all",
          varsIgnorePattern: "^_",
          args: "after-used",
          argsIgnorePattern: "^_",
        },
      ],
      "unicorn/no-abusive-eslint-disable": "error",
      "vitest/expect-expect": "off",
      "vitest/no-conditional-expect": "off",
      "vitest/require-mock-type-parameters": "off",
      "no-restricted-imports": ["error", { patterns: vitestImportPatterns }],
    },
    overrides: [
      {
        files: ["apps/web/**/*", "packages/report-ui/**/*"],
        env: { browser: true },
      },
      {
        files: ["scripts/**/*", "apps/e2e/**/*", "**/*.config.ts"],
        env: { node: true },
      },
    ],
  },
  fmt: {
    tabWidth: 2,
    semi: false,
    singleQuote: false,
    trailingComma: "es5",
    arrowParens: "always",
    bracketSpacing: true,
    bracketSameLine: false,
    printWidth: 80,
    endOfLine: "lf",
    sortPackageJson: false,
    sortTailwindcss: {
      stylesheet: "./apps/web/src/styles.css",
      functions: ["cn", "cva"],
    },
    ignorePatterns: [
      ...ignorePatterns,
      "**/*.md",
      "crates/**",
      "fixtures/**",
      "pnpm-lock.yaml",
      "Cargo.lock",
    ],
  },
})
