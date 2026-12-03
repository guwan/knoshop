import { useEffect, useState, type ReactNode } from 'react';
import { createBrowserRouter, Navigate } from 'react-router-dom';
import { Spin } from 'antd';
import { api } from '../services/api';
import { AppLayout } from './layout';
import { SetupPage } from '../pages/setup';
import { LoginPage } from '../pages/login';
import { DashboardPage } from '../pages/dashboard';
import { MarketplacePage } from '../pages/marketplace';
import { JobsPage } from '../pages/jobs';
import { ServersPage } from '../pages/servers';
import { SettingsPage } from '../pages/settings';

function RequireAuth({ children }: { children: ReactNode }) {
  const [state, setState] = useState<'loading' | 'ok' | 'no'>('loading');
  useEffect(() => {
    api.me().then(() => setState('ok')).catch(() => setState('no'));
  }, []);
  if (state === 'loading') return <div style={{ display: 'grid', placeItems: 'center', height: '100vh' }}><Spin size="large" /></div>;
  if (state === 'no') return <Navigate to="/login" replace />;
  return <>{children}</>;
}

export const router = createBrowserRouter([
  { path: '/setup', element: <SetupPage /> },
  { path: '/login', element: <LoginPage /> },
  {
    path: '/',
    element: <RequireAuth><AppLayout /></RequireAuth>,
    children: [
      { index: true, element: <DashboardPage /> },
      { path: 'marketplace', element: <MarketplacePage /> },
      { path: 'jobs', element: <JobsPage /> },
      { path: 'servers', element: <ServersPage /> },
      { path: 'settings', element: <SettingsPage /> }
    ]
  }
]);
