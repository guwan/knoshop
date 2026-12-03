import { useEffect, useState } from 'react';
import { Select, Tag, Tooltip } from 'antd';
import { api, currentServerId, setCurrentServerId } from '../services/api';
import type { ServerInfo } from '@knoshop/contracts';

export function ServerSwitcher({ compact = false }: { compact?: boolean }) {
  const [servers, setServers] = useState<ServerInfo[]>([]);
  const [value, setValue] = useState(currentServerId());

  useEffect(() => {
    let active = true;
    api.servers().then((list) => { if (active) setServers(list); }).catch(() => undefined);
    return () => { active = false; };
  }, []);

  return (
    <Select
      value={value}
      onChange={(next) => { setValue(next); setCurrentServerId(next); }}
      style={{ minWidth: compact ? 140 : 200 }}
      options={[
        { value: 'local', label: <span>本机 <Tag color="blue">local</Tag></span> },
        ...servers.filter((item) => item.kind !== 'local').map((item) => ({
          value: item.id,
          label: (
            <Tooltip title={`${item.username}@${item.host}:${item.port}`}>
              <span>{item.name} <Tag color={item.status === 'online' ? 'green' : 'default'}>{item.status}</Tag></span>
            </Tooltip>
          )
        }))
      ]}
    />
  );
}
