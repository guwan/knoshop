import type { ReactNode } from 'react';
import { createBrowserRouter, Navigate } from 'react-router-dom';
import { isLoggedIn } from '../services/api';
import { AdminLayout } from './layout';
import { LoginPage } from '../pages/login';
import { OsReleasesPage } from '../pages/os-releases';
import { SoftwareVersionsPage } from '../pages/software-versions';
import { PacksPage } from '../pages/packs';
import { ScriptsPage } from '../pages/scripts';
import { ResolveTestPage } from '../pages/resolve-test';
import { AuditLogsPage } from '../pages/audit-logs';

function Guard({ children }: { children: ReactNode }) {
  return isLoggedIn() ? <>{children}</> : <Navigate to="/login" replace />;
}

export const router = createBrowserRouter([
  { path: '/login', element: <LoginPage /> },
  { path: '/', element: <Navigate to="/os-releases" replace /> },
  ...[
    ['os-releases', OsReleasesPage],
    ['software-versions', SoftwareVersionsPage],
    ['packs', PacksPage],
    ['scripts', ScriptsPage],
    ['resolve-test', ResolveTestPage],
    ['audit-logs', AuditLogsPage]
  ].map(([path, Page]) => ({
    path: `/${path as string}`,
    element: <Guard><AdminLayout><Page /></AdminLayout></Guard>
  }))
]);
