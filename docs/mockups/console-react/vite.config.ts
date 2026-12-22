import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { defineConfig } from "vite"
import { viteSingleFile } from "vite-plugin-singlefile"

// Un seul fichier HTML autonome : `npm run build` le copie dans `maquette.html`.
export default defineConfig({
  plugins: [react(), tailwindcss(), viteSingleFile()],
  // La police et les styles de la page publique sont lus à leur place, dans `web/`.
  server: { fs: { allow: ["../../.."] } },
})
