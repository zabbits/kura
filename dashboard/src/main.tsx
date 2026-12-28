import './studio.css'

import { QueryClientProvider } from '@tanstack/react-query'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { client } from './api'
import { Dashboard } from './Dashboard'
import { Notice } from './ui'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={client}>
      <Dashboard />
      <Notice />
    </QueryClientProvider>
  </StrictMode>,
)
