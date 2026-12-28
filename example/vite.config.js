import mkcert from 'vite-plugin-mkcert'

// https://vitejs.dev/config/
// A plain object: vite is only a dependency of the plugin, so it cannot be imported from here
export default {
  server: {
    https: true,
    open: '/video.html',
  },
  plugins: [mkcert()],
}
