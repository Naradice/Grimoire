/** @type {import('ts-jest').JestConfigWithTsJest} */
const baseConfig = {
  preset: 'ts-jest',
  testEnvironment: 'node',
  // Inside the checkout (and ignored with node_modules) rather than the shared
  // `%TEMP%\jest`. Several worktrees run Jest at once, and on Windows one
  // run writing the shared cache made another's read of it fail with EPERM, which
  // took a whole suite down before any test in it ran.
  cacheDirectory: '<rootDir>/node_modules/.cache/jest',
  transform: {
    '^.+\\.tsx?$': ['ts-jest', { tsconfig: 'tsconfig.jest.json' }],
    // ESM-only packages, compiled to CommonJS for Jest.
    '^.+[/\\\\](@opencode[/\\\\]client|@naradice[/\\\\]inbox|parse5|entities)[/\\\\].+\\.js$': ['ts-jest', {
      tsconfig: { allowJs: true, esModuleInterop: true, module: 'CommonJS', target: 'ES2022' },
    }],
  },
  roots: ['<rootDir>/src', '<rootDir>/tests'],
  moduleFileExtensions: ['ts', 'tsx', 'js', 'jsx', 'json', 'node'],
  setupFilesAfterEnv: ['<rootDir>/tests/setupWindow.ts'],
  moduleNameMapper: {
    '^@/(.*)$': '<rootDir>/src/$1',
    '^@test/(.*)$': '<rootDir>/tests/$1',
    '^@anthropic-ai/claude-agent-sdk$': '<rootDir>/tests/__mocks__/claude-agent-sdk.ts',
    '^@opencode/client$': '<rootDir>/node_modules/@opencode/client/dist/promise/index.js',
    '^@naradice/inbox$': '<rootDir>/node_modules/@naradice/inbox/dist/index.js',
    '^obsidian$': '<rootDir>/tests/__mocks__/obsidian.ts',
    '^@modelcontextprotocol/sdk/(.*)$': '<rootDir>/node_modules/@modelcontextprotocol/sdk/dist/cjs/$1',
  },
  transformIgnorePatterns: [
    'node_modules/(?!(@anthropic-ai/claude-agent-sdk|@opencode/client|@naradice/inbox|parse5|entities)/)',
  ],
};

module.exports = {
  projects: [
    {
      ...baseConfig,
      displayName: 'unit',
      testMatch: ['<rootDir>/tests/unit/**/*.test.ts'],
    },
    {
      ...baseConfig,
      displayName: 'integration',
      testMatch: ['<rootDir>/tests/integration/**/*.test.ts'],
    },
  ],
  collectCoverageFrom: [
    'src/**/*.ts',
    '!src/**/*.d.ts',
  ],
  coverageDirectory: 'coverage',
};
