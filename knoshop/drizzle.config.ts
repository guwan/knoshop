import { defineConfig } from 'drizzle-kit';

export default defineConfig({
  schema: './src/store.ts',
  out: './drizzle',
  dialect: 'sqlite',
  dbCredentials: { url: process.env.KSHOP_DB_PATH ?? './.data/knoshop.db' }
});
