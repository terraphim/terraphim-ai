// @ts-nocheck
export const CONFIG = {
	ServerURL:
		import.meta.env.MODE !== 'production'
			? 'http://localhost:8000'
			: `${location.protocol}//${window.location.host}` || '/',
	// ServerURL: location.protocol + '//'+window.location.host || '/',
	// ServerURL: "https://alexmikhalev.terraphim.cloud",
	// Optional config-plane key (TERRAPHIM_SERVER_API_KEY on the server), sent
	// as `Authorization: Bearer`. Unset for desktop and dev servers, which run
	// in loopback mode (#3543).
	ServerApiKey: import.meta.env.VITE_TERRAPHIM_SERVER_API_KEY || undefined,
};
