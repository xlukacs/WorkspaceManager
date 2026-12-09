import React from 'react'
import appLogo from '../../../assets/logo.png'

interface AppLogoProps {
  className?: string
  /** Set when visible text next to the logo already names the app, so screen readers say it once. */
  decorative?: boolean
}

export function AppLogo({ className, decorative = false }: AppLogoProps) {
  return (
    <img
      src={appLogo}
      alt={decorative ? '' : 'Workspace Manager'}
      className={className}
      draggable={false}
    />
  )
}
