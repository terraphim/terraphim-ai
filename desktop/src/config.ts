// @ts-nocheck
export const CONFIG = {
	ServerURL:
		import.meta.env.MODE !== 'production'
			? 'http://localhost:8000'
			: `${location.protocol}//${window.location.host}` || '/',
	// ServerURL: location.protocol + '//'+window.location.host || '/',
	// ServerURL: "https://alexmikhalev.terraphim.cloud",
	// No config-plane key here: a VITE_* value is compiled into the public
	// bundle. The UI talks to a loopback-mode server with no key (#3543).
};
