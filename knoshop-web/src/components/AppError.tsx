import { Alert, Button, Space } from 'antd';
import { RequestError } from '../services/api';

export function AppError({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  if (!error) return null;
  const requestError = error instanceof RequestError ? error : undefined;
  const code = requestError?.code ?? 'KSH-5000';
  const message = error instanceof Error ? error.message : String(error);
  return (
    <Alert
      type="error"
      showIcon
      message={message}
      description={
        <Space direction="vertical" size={4}>
          <span>
            错误码：<a href={`/help#${code}`}>{code}</a>
          </span>
          {onRetry ? <Button size="small" onClick={onRetry}>重试</Button> : null}
        </Space>
      }
    />
  );
}
