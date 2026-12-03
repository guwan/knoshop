import { useState } from 'react';
import { Link, Outlet, useLocation, useNavigate } from 'react-router-dom';
import { ProLayout } from '@ant-design/pro-components';
import { Button, Dropdown, message } from 'antd';
import { api } from '../services/api';
import { ServerSwitcher } from '../components/ServerSwitcher';

const menuItems = [
  { path: '/', name: '仪表盘', icon: '📊' },
  { path: '/marketplace', name: '服务包市场', icon: '📦' },
  { path: '/jobs', name: '作业中心', icon: '🧾' },
  { path: '/servers', name: '服务器管理', icon: '🖥️' },
  { path: '/settings', name: '设置', icon: '⚙️' }
];

export function AppLayout() {
  const location = useLocation();
  const navigate = useNavigate();
  const [collapsed, setCollapsed] = useState(false);
  const [, contextHolder] = message.useMessage();

  return (
    <>
      <ProLayout
        title="knoshop"
        logo={<span style={{ fontWeight: 700, fontSize: 18 }}>K</span>}
        location={{ pathname: location.pathname }}
        collapsed={collapsed}
        onCollapse={setCollapsed}
        route={{ path: '/', routes: menuItems }}
        menuItemRender={(item, dom) => (
          <Link to={item.path ?? '/'} onClick={() => undefined}>{dom}</Link>
        )}
        actionsRender={() => [
          <ServerSwitcher key="switcher" compact />,
          <Dropdown
            key="user"
            menu={{
              items: [
                { key: 'password', label: '修改密码', onClick: () => navigate('/settings') },
                { key: 'logout', label: '退出登录', onClick: () => api.logout().finally(() => navigate('/login')) }
              ]
            }}
          >
            <Button type="text">管理员 ▾</Button>
          </Dropdown>
        ]}
      >
        <div style={{ padding: 24, maxWidth: 1400, margin: '0 auto' }}>
          <Outlet />
        </div>
      </ProLayout>
      {contextHolder}
    </>
  );
}
