import type { ReactNode } from 'react';
import { Link, useLocation, useNavigate } from 'react-router-dom';
import { ProLayout } from '@ant-design/pro-components';
import { Button } from 'antd';
import { clearTokens } from '../services/api';

const routes = [
  { path: '/os-releases', name: 'OS 矩阵', icon: '🐧' },
  { path: '/software-versions', name: '软件与版本', icon: '🧩' },
  { path: '/packs', name: '服务包编排', icon: '📦' },
  { path: '/scripts', name: '脚本管理', icon: '📜' },
  { path: '/resolve-test', name: '解析测试台', icon: '🔍' },
  { path: '/audit-logs', name: '审计日志', icon: '📚' }
];

export function AdminLayout({ children }: { children: ReactNode }) {
  const location = useLocation();
  const navigate = useNavigate();
  return (
    <ProLayout
      title="knoshop 中台"
      logo={<span style={{ fontWeight: 700, fontSize: 18 }}>K</span>}
      location={{ pathname: location.pathname }}
      route={{ path: '/', routes }}
      menuItemRender={(item, dom) => <Link to={item.path ?? '/'}>{dom}</Link>}
      actionsRender={() => [
        <Button key="logout" type="text" onClick={() => { clearTokens(); navigate('/login'); }}>退出</Button>
      ]}
    >
      <div style={{ padding: 24, maxWidth: 1400, margin: '0 auto' }}>{children}</div>
    </ProLayout>
  );
}
