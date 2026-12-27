import { render, screen } from '@testing-library/react';
import App from './App';

describe('App', () => {
  it('renders the EchoClip name and subtitle', () => {
    render(<App />);

    expect(screen.getByRole('heading', { name: 'EchoClip' })).toBeInTheDocument();
    expect(screen.getByText('Local Semantic Memory — v0.1.0')).toBeInTheDocument();
  });
});
