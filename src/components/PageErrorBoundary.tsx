import { Component, type ReactNode } from "react";
import { useLocation } from "react-router-dom";

/**
 * Shows a page's error instead of a blank screen. Resets when you go to
 * another page.
 */
export function PageErrorBoundary({ children }: { children: ReactNode }) {
  const location = useLocation();
  return <Boundary key={location.pathname + location.search}>{children}</Boundary>;
}

class Boundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state = { error: null as Error | null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error) {
    console.error(error);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="page stack">
        <div className="error">
          <b>This page ran into an error and couldn't be shown.</b>
          <div className="small" style={{ marginTop: 8, whiteSpace: "pre-wrap", userSelect: "text" }}>
            {String(error.stack || error)}
          </div>
        </div>
        <div className="row gap">
          <button className="btn" onClick={() => history.back()}>
            ← Back
          </button>
          <button className="btn ghost" onClick={() => this.setState({ error: null })}>
            Try again
          </button>
        </div>
      </div>
    );
  }
}
